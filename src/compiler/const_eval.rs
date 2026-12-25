//! Pure, fuel-limited compile-time evaluation for `const` and `const func`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::Result;
use crate::ast::{
    BinaryOp, Block, CatchPattern, DelTarget, DestructElem, DestructPattern, Expr, ExprKind,
    FStringPart, ForItem, FuncParam, LValue, Pattern, PatternElem, Program, ProtocolMember,
    SourceLoc, Stmt, UnaryOp,
};
use crate::compiler::const_effect;
use crate::compiler::module_interface;
use crate::error::RuntimeError;
use crate::value::{FrozenValue, Num, Value, ValueKey, compare_values};

const MAX_CONST_STEPS: usize = 100_000;
const MAX_CONST_DEPTH: usize = 256;
const MAX_CONST_ALLOC: usize = 4 * 1024 * 1024;
const MAX_CONST_NODES: usize = 50_000;

#[derive(Clone, Debug, Default)]
pub struct CompileTimeModule {
    pub name: String,
    pub values: HashMap<String, Value>,
}

impl CompileTimeModule {
    #[must_use]
    pub fn new(name: impl Into<String>, values: HashMap<String, Value>) -> Self {
        Self {
            name: name.into(),
            values,
        }
    }

    #[must_use]
    pub fn get(&self, field: &str) -> Option<&Value> {
        self.values.get(field)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConstImports {
    pub values: HashMap<String, Value>,
    pub modules: HashMap<String, CompileTimeModule>,
}

#[derive(Clone, Default)]
pub struct ConstContext {
    values: HashMap<String, Value>,
    modules: HashMap<String, CompileTimeModule>,
    functions: HashMap<String, ConstFunction>,
    /// User bindings declared at the program top level; these shadow globals.
    top_bindings: HashSet<String>,
    /// Every name bound anywhere in the program, used only for conservative
    /// runtime-folding checks where the enclosing lexical scope is unknown.
    all_bindings: HashSet<String>,
}

#[derive(Clone)]
struct ConstFunction {
    params: Vec<FuncParam>,
    return_type: Option<Expr>,
    return_strong: bool,
    body: Block,
    loc: SourceLoc,
}

#[derive(Default)]
struct EvalLocals {
    values: HashMap<String, Value>,
    mutable: HashSet<String>,
    /// True for opportunistic runtime folding, which does not know the
    /// enclosing runtime function's local bindings.
    conservative_builtins: bool,
}

struct EvalState {
    steps: usize,
    depth: usize,
    alloc: usize,
    nodes: usize,
    stack: Vec<Frame>,
    counts: HashMap<String, usize>,
    memo: HashMap<MemoKey, Value>,
    active: HashSet<MemoKey>,
}

#[derive(Clone, Debug)]
struct Frame {
    name: String,
    loc: SourceLoc,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct MemoKey {
    name: String,
    args: String,
}

enum Flow {
    Normal,
    Return(Value),
    Break(Option<String>),
    LoopContinue(Option<String>),
}

#[derive(Clone, Copy)]
struct BindMode {
    mutable: bool,
    declaring: bool,
}

struct ForBlocks<'a> {
    body: &'a Block,
    else_block: Option<&'a Block>,
}

enum ConstValue {
    Value(Value),
    Module(CompileTimeModule),
}

impl ConstContext {
    pub fn build(program: &Program) -> Result<Self> {
        Self::build_with_imports(program, ConstImports::default())
    }

    pub fn build_with_values(program: &Program, values: HashMap<String, Value>) -> Result<Self> {
        Self::build_with_imports(
            program,
            ConstImports {
                values,
                modules: HashMap::new(),
            },
        )
    }

    pub fn build_with_imports(program: &Program, imports: ConstImports) -> Result<Self> {
        let bindings = collect_program_bindings(program);
        let mut cx = Self {
            values: imports.values,
            modules: imports.modules,
            functions: HashMap::new(),
            top_bindings: bindings.top_level,
            all_bindings: bindings.all,
        };
        for located in &program.stmts {
            if let Stmt::FuncDecl {
                name,
                params,
                body,
                is_const: true,
                decorators,
                is_generator,
                type_params,
                return_type,
                return_strong,
                ..
            } = &located.stmt
            {
                if *is_generator || !decorators.is_empty() || !type_params.is_empty() {
                    return Err(RuntimeError::msg(format!(
                        "const func `{name}` cannot be a generator, decorated, or generic"
                    )));
                }
                if params.iter().any(|param| param.implicit) {
                    return Err(RuntimeError::msg(format!(
                        "const func `{name}` does not support implicit runtime conversions"
                    )));
                }
                cx.functions.insert(
                    name.clone(),
                    ConstFunction {
                        params: params.clone(),
                        return_type: return_type.clone(),
                        return_strong: *return_strong,
                        body: body.clone(),
                        loc: SourceLoc::new(located.line, located.column),
                    },
                );
            }
        }
        for (name, function) in &cx.functions {
            let mut locals: HashSet<String> = HashSet::new();
            for param in &function.params {
                locals.extend(param.bound_names());
                if let Some(default) = &param.default_expr {
                    cx.validate_expr(default, &HashSet::new())?;
                }
            }
            cx.validate_block(&function.body, &mut locals)
                .map_err(|error| {
                    RuntimeError::msg(format!(
                        "const func `{name}` has forbidden effect: {}",
                        error.message()
                    ))
                })?;
        }
        let mut state = EvalState::new();
        for located in &program.stmts {
            if let Stmt::VarDecl {
                name,
                init: Some(init),
                is_const: true,
                ..
            } = &located.stmt
            {
                let value = cx
                    .eval_required(init, &EvalLocals::default(), &mut state)
                    .map_err(|error| {
                        RuntimeError::msg(format!(
                            "const `{name}` cannot be evaluated: {}",
                            error.message()
                        ))
                    })?;
                cx.values.insert(name.clone(), value);
            }
        }
        Ok(cx)
    }

    #[must_use]
    pub fn is_const_function(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    #[must_use]
    pub fn is_module(&self, name: &str) -> bool {
        self.modules.contains_key(name)
    }

    #[must_use]
    pub fn value(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    #[must_use]
    pub fn module(&self, name: &str) -> Option<&CompileTimeModule> {
        self.modules.get(name)
    }

    pub fn try_eval(&self, expr: &Expr) -> Result<Option<Value>> {
        let locals = EvalLocals {
            conservative_builtins: true,
            ..EvalLocals::default()
        };
        match self.eval(expr, &locals, &mut EvalState::new())? {
            Some(ConstValue::Value(value)) => Ok(Some(value)),
            Some(ConstValue::Module(_)) | None => Ok(None),
        }
    }

    fn eval_required(
        &self,
        expr: &Expr,
        locals: &EvalLocals,
        state: &mut EvalState,
    ) -> Result<Value> {
        match self.eval(expr, locals, state)? {
            Some(ConstValue::Value(value)) => Ok(value),
            Some(ConstValue::Module(module)) => Err(state.error(
                expr.loc,
                format!(
                    "compile-time module `{}` is a namespace, not a value",
                    module.name
                ),
            )),
            None => Err(state.error(
                expr.loc,
                "expression depends on a runtime value or unsupported operation",
            )),
        }
    }

    fn eval(
        &self,
        expr: &Expr,
        locals: &EvalLocals,
        state: &mut EvalState,
    ) -> Result<Option<ConstValue>> {
        state.tick(expr.loc, "expression")?;
        let value = match &expr.kind {
            ExprKind::Number(text) => crate::value::number_literal(text)?,
            ExprKind::String(text) => {
                state.charge(text.len(), 1, expr.loc)?;
                Value::Text(text.clone())
            }
            ExprKind::Bool(value) => Value::Bool(*value),
            ExprKind::None => Value::None,
            ExprKind::Bytes(bytes) => {
                state.charge(bytes.len(), 1, expr.loc)?;
                Value::Bytes(Arc::new(bytes.clone()))
            }
            ExprKind::Var(name) => {
                if let Some(value) = locals.values.get(name).or_else(|| self.values.get(name)) {
                    return Ok(Some(ConstValue::Value(value.clone())));
                }
                if let Some(module) = self.modules.get(name) {
                    return Ok(Some(ConstValue::Module(module.clone())));
                }
                return Ok(None);
            }
            ExprKind::Member { object, field } => {
                return Ok(Some(ConstValue::Value(
                    self.eval_member(object, field, locals, state, expr.loc)?,
                )));
            }
            ExprKind::List(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(self.eval_required(item, locals, state)?);
                }
                state.charge_collection(values.len(), expr.loc)?;
                Value::Frozen(Arc::new(FrozenValue::List(values.into())))
            }
            ExprKind::Tuple(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let Some(ConstValue::Value(value)) = self.eval(item, locals, state)? else {
                        return Ok(None);
                    };
                    values.push(value);
                }
                state.charge_collection(values.len(), expr.loc)?;
                Value::Tuple(Arc::from(values.into_boxed_slice()))
            }
            ExprKind::Dict(entries) => {
                let mut values: Vec<(ValueKey, Value)> = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    let key = ValueKey::from_value(&self.eval_required(key, locals, state)?)?;
                    let value = self.eval_required(value, locals, state)?;
                    if let Some((_, current)) =
                        values.iter_mut().find(|(candidate, _)| candidate == &key)
                    {
                        *current = value;
                    } else {
                        values.push((key, value));
                    }
                }
                state.charge_collection(values.len(), expr.loc)?;
                Value::Frozen(Arc::new(FrozenValue::Dict(values.into())))
            }
            ExprKind::Set(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let key = ValueKey::from_value(&self.eval_required(item, locals, state)?)?;
                    if !values.contains(&key) {
                        values.push(key);
                    }
                }
                state.charge_collection(values.len(), expr.loc)?;
                Value::Frozen(Arc::new(FrozenValue::Set(values.into())))
            }
            ExprKind::Index { object, index } => {
                let object = self.eval_required(object, locals, state)?;
                let index = self.eval_required(index, locals, state)?;
                index_value(&object, &index, expr.loc, state)?
            }
            ExprKind::Slice {
                object,
                start,
                end,
                step,
            } => {
                let object = self.eval_required(object, locals, state)?;
                let start = start
                    .as_deref()
                    .map(|expr| self.eval_required(expr, locals, state))
                    .transpose()?;
                let end = end
                    .as_deref()
                    .map(|expr| self.eval_required(expr, locals, state))
                    .transpose()?;
                let step = step
                    .as_deref()
                    .map(|expr| self.eval_required(expr, locals, state))
                    .transpose()?;
                slice_value(
                    &object,
                    start.as_ref(),
                    end.as_ref(),
                    step.as_ref(),
                    expr.loc,
                    state,
                )?
            }
            ExprKind::Unary { op, operand } => {
                let Some(ConstValue::Value(operand)) = self.eval(operand, locals, state)? else {
                    return Ok(None);
                };
                match op {
                    UnaryOp::Neg => operand.neg()?,
                    UnaryOp::Invert => operand.invert()?,
                    UnaryOp::Not => match operand {
                        Value::Bool(value) => Value::Bool(!value),
                        _ => {
                            return Err(state
                                .error(expr.loc, "compile-time `!` requires a boolean operand"));
                        }
                    },
                    UnaryOp::TruthyNot => Value::Bool(!truthy(&operand)),
                }
            }
            ExprKind::Binary { op, left, right } => {
                let Some(ConstValue::Value(left)) = self.eval(left, locals, state)? else {
                    return Ok(None);
                };
                if *op == BinaryOp::And && !truthy(&left) {
                    return Ok(Some(ConstValue::Value(left)));
                }
                if *op == BinaryOp::Or && truthy(&left) {
                    return Ok(Some(ConstValue::Value(left)));
                }
                let Some(ConstValue::Value(right)) = self.eval(right, locals, state)? else {
                    return Ok(None);
                };
                eval_binary(*op, &left, &right)?
            }
            ExprKind::IfThenElse {
                cond,
                then_expr,
                else_expr,
            } => {
                let Some(ConstValue::Value(cond)) = self.eval(cond, locals, state)? else {
                    return Ok(None);
                };
                if truthy(&cond) {
                    let Some(ConstValue::Value(value)) = self.eval(then_expr, locals, state)?
                    else {
                        return Ok(None);
                    };
                    value
                } else {
                    let Some(ConstValue::Value(value)) = self.eval(else_expr, locals, state)?
                    else {
                        return Ok(None);
                    };
                    value
                }
            }
            ExprKind::Call { callee, args } => {
                return self.eval_call(callee, args, locals, state, expr.loc);
            }
            _ => return Ok(None),
        };
        Ok(Some(ConstValue::Value(value)))
    }

    fn eval_member(
        &self,
        object: &Expr,
        field: &str,
        locals: &EvalLocals,
        state: &mut EvalState,
        loc: SourceLoc,
    ) -> Result<Value> {
        match self.eval(object, locals, state)? {
            Some(ConstValue::Module(module)) => module.get(field).cloned().ok_or_else(|| {
                state.error(
                    loc,
                    format!(
                        "compile-time module `{}` has no public const `{field}`",
                        module.name
                    ),
                )
            }),
            Some(ConstValue::Value(_)) => Err(state.error(
                loc,
                "compile-time member access is only supported on imported module namespaces",
            )),
            None => Err(state.error(
                loc,
                "expression depends on a runtime value or unsupported operation",
            )),
        }
    }

    fn eval_call(
        &self,
        callee: &Expr,
        args: &[crate::ast::CallArg],
        locals: &EvalLocals,
        state: &mut EvalState,
        loc: SourceLoc,
    ) -> Result<Option<ConstValue>> {
        let ExprKind::Var(name) = &callee.kind else {
            return Ok(None);
        };
        let mut values = Vec::with_capacity(args.len());
        let mut named = crate::value::DictMap::new();
        for arg in args {
            let Some(ConstValue::Value(value)) = self.eval(&arg.value, locals, state)? else {
                return Ok(None);
            };
            if arg.is_splat {
                values.extend(sequence_items(&value, loc, state)?);
            } else if arg.is_kwsplat {
                let Value::Frozen(frozen) = &value else {
                    return Err(state.error(loc, "** argument must be a dict"));
                };
                let FrozenValue::Dict(entries) = frozen.as_ref() else {
                    return Err(state.error(loc, "** argument must be a dict"));
                };
                for (key, value) in entries.iter() {
                    let ValueKey::Text(key) = key else {
                        return Err(state.error(loc, "keyword keys must be text"));
                    };
                    if named.contains_key(&ValueKey::Text(key.clone())) {
                        return Err(state.error(loc, format!("duplicate keyword `{key}`")));
                    }
                    named.insert(ValueKey::Text(key.clone()), value.clone());
                }
            } else if let Some(key) = &arg.name {
                if named.contains_key(&ValueKey::Text(key.clone())) {
                    return Err(state.error(loc, format!("duplicate keyword `{key}`")));
                }
                named.insert(ValueKey::Text(key.clone()), value);
            } else {
                values.push(value);
            }
        }
        // Local bindings and user functions take precedence over global
        // builtins, matching runtime name resolution.
        if locals.values.contains_key(name) {
            return Ok(None);
        }
        if let Some(function) = self.functions.get(name).cloned() {
            let mut positional = values.into_iter();
            let mut bound = Vec::with_capacity(function.params.len());
            for param in &function.params {
                let value = if param.is_variadic {
                    Value::Frozen(Arc::new(FrozenValue::List(
                        positional.by_ref().collect::<Vec<_>>().into(),
                    )))
                } else if param.is_kwvariadic {
                    let entries = named
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect::<Vec<_>>();
                    named.clear();
                    Value::Frozen(Arc::new(FrozenValue::Dict(entries.into())))
                } else if let Some(value) = positional.next() {
                    if named.contains_key(&ValueKey::Text(param.name.clone())) {
                        return Err(state.error(
                            loc,
                            format!("multiple values for argument `{}`", param.name),
                        ));
                    }
                    value
                } else if let Some(value) = named.remove(&ValueKey::Text(param.name.clone())) {
                    value
                } else if let Some(default) = &param.default_expr {
                    self.eval_required(default, &EvalLocals::default(), state)?
                } else {
                    return Err(state.error(loc, format!("missing argument `{}`", param.name)));
                };
                bound.push(value);
            }
            if positional.next().is_some() || !named.is_empty() {
                return Err(state.error(loc, format!("unexpected arguments for `{name}`")));
            }
            let value = self.call_function(name, &function, bound, loc, state)?;
            return Ok(Some(ConstValue::Value(value)));
        }
        if self.values.contains_key(name)
            || self.modules.contains_key(name)
            || self.top_bindings.contains(name)
            || !const_effect::is_pure_builtin(name)
            || (locals.conservative_builtins && self.all_bindings.contains(name))
        {
            return Ok(None);
        }
        if !named.is_empty() {
            return Err(state.error(loc, "builtin does not accept keyword arguments"));
        }
        Ok(Some(ConstValue::Value(
            const_effect::eval_pure_builtin(name, &values)
                .map_err(|error| state.error(loc, error.message()))?,
        )))
    }

    fn call_function(
        &self,
        name: &str,
        function: &ConstFunction,
        args: Vec<Value>,
        loc: SourceLoc,
        state: &mut EvalState,
    ) -> Result<Value> {
        let key = MemoKey {
            name: name.to_string(),
            args: fingerprint_args(&args)?,
        };
        for (param, value) in function.params.iter().zip(&args) {
            if param.type_strong
                && let Some(annotation) = &param.type_expr
            {
                check_const_contract(
                    value,
                    annotation,
                    &format!("parameter '{}'", param.name),
                    loc,
                    state,
                )?;
            }
        }
        if let Some(value) = state.memo.get(&key) {
            return Ok(value.clone());
        }
        if !state.active.insert(key.clone()) {
            return Err(state.error(
                loc,
                format!("compile-time recursion cycle involving `{name}`"),
            ));
        }
        state.enter(name, loc)?;
        let mut call_locals = EvalLocals::default();
        for (param, value) in function.params.iter().zip(args) {
            if let Some(pattern) = &param.pattern {
                bind_pattern(
                    self,
                    pattern,
                    &value,
                    &mut call_locals,
                    BindMode {
                        mutable: false,
                        declaring: true,
                    },
                    loc,
                    state,
                )?;
            } else {
                call_locals.values.insert(param.name.clone(), value);
            }
        }
        let result = match self.exec_block_value(&function.body, &mut call_locals, state, true) {
            Ok(Flow::Return(value)) => Ok(value),
            Ok(Flow::Normal) => Ok(Value::None),
            Ok(Flow::Break(_) | Flow::LoopContinue(_)) => {
                Err(state.error(function.loc, "loop control escaped const func"))
            }
            Err(error) => Err(error),
        };
        state.leave();
        state.active.remove(&key);
        let value = result?;
        if function.return_strong
            && let Some(annotation) = &function.return_type
        {
            check_const_contract(&value, annotation, "return", loc, state)?;
        }
        state.memo.insert(key, value.clone());
        Ok(value)
    }

    fn exec_block(
        &self,
        block: &Block,
        locals: &mut EvalLocals,
        state: &mut EvalState,
    ) -> Result<Flow> {
        self.exec_block_value(block, locals, state, false)
    }

    fn exec_block_value(
        &self,
        block: &Block,
        locals: &mut EvalLocals,
        state: &mut EvalState,
        as_value: bool,
    ) -> Result<Flow> {
        let last_value_index = block
            .iter()
            .rposition(|stmt| !matches!(stmt.stmt, Stmt::Comment { .. }));
        for (index, located) in block.iter().enumerate() {
            let tail = as_value && Some(index) == last_value_index;
            state.tick(SourceLoc::new(located.line, located.column), "statement")?;
            let loc = SourceLoc::new(located.line, located.column);
            match &located.stmt {
                Stmt::Return(value) => {
                    return Ok(Flow::Return(match value {
                        Some(expr) => self.eval_required(expr, locals, state)?,
                        None => Value::None,
                    }));
                }
                Stmt::VarDecl {
                    name,
                    init: Some(init),
                    is_var,
                    ..
                } => {
                    let value = self.eval_required(init, locals, state)?;
                    locals.values.insert(name.clone(), value);
                    if *is_var {
                        locals.mutable.insert(name.clone());
                    } else {
                        locals.mutable.remove(name);
                    }
                }
                Stmt::DestructDecl {
                    pattern,
                    init,
                    is_var,
                    ..
                } => {
                    let value = self.eval_required(init, locals, state)?;
                    bind_pattern(
                        self,
                        pattern,
                        &value,
                        locals,
                        BindMode {
                            mutable: *is_var,
                            declaring: true,
                        },
                        loc,
                        state,
                    )?;
                }
                Stmt::Assign {
                    target: LValue::Name(name),
                    value,
                } if locals.values.contains_key(name) => {
                    if !locals.mutable.contains(name) {
                        return Err(state.error(
                            loc,
                            format!("cannot assign to immutable binding `{name}` in const func"),
                        ));
                    }
                    let value = self.eval_required(value, locals, state)?;
                    locals.values.insert(name.clone(), value);
                }
                Stmt::DestructAssign { pattern, value } => {
                    let value = self.eval_required(value, locals, state)?;
                    bind_pattern(
                        self,
                        pattern,
                        &value,
                        locals,
                        BindMode {
                            mutable: true,
                            declaring: false,
                        },
                        loc,
                        state,
                    )?;
                }
                Stmt::If {
                    cond,
                    then_block,
                    elifs,
                    else_block,
                } => {
                    let selected = if truthy(&self.eval_required(cond, locals, state)?) {
                        Some(then_block)
                    } else {
                        let mut selected = None;
                        for (cond, block) in elifs {
                            if truthy(&self.eval_required(cond, locals, state)?) {
                                selected = Some(block);
                                break;
                            }
                        }
                        selected.or(else_block.as_ref())
                    };
                    if let Some(selected) = selected {
                        match self.exec_block_value(selected, locals, state, tail)? {
                            Flow::Normal => {}
                            flow => return Ok(flow),
                        }
                    }
                }
                Stmt::While { label, cond, body } => {
                    while truthy(&self.eval_required(cond, locals, state)?) {
                        match self.exec_block(body, locals, state)? {
                            flow @ Flow::Return(_) => return Ok(flow),
                            Flow::Break(target) if target.is_none() || target == *label => break,
                            Flow::LoopContinue(target) if target.is_none() || target == *label => {}
                            flow @ (Flow::Break(_) | Flow::LoopContinue(_)) => return Ok(flow),
                            Flow::Normal => {}
                        }
                    }
                }
                Stmt::Loop { label, count, body } => {
                    let count = match count {
                        Some(expr) => match self.eval_required(expr, locals, state)? {
                            Value::Num(n) => n.to_i64().ok_or_else(|| {
                                state.error(loc, "const loop count must be an integer")
                            })?,
                            _ => return Err(state.error(loc, "const loop count must be a number")),
                        },
                        None => i64::MAX,
                    };
                    if count < 0 {
                        return Err(state.error(loc, "const loop count cannot be negative"));
                    }
                    for _ in 0..count {
                        match self.exec_block(body, locals, state)? {
                            flow @ Flow::Return(_) => return Ok(flow),
                            Flow::Break(target) if target.is_none() || target == *label => break,
                            Flow::LoopContinue(target) if target.is_none() || target == *label => {}
                            flow @ (Flow::Break(_) | Flow::LoopContinue(_)) => return Ok(flow),
                            Flow::Normal => {}
                        }
                    }
                }
                Stmt::For {
                    label,
                    items,
                    body,
                    else_block,
                } => {
                    match self.exec_for(
                        label.as_deref(),
                        items,
                        ForBlocks {
                            body,
                            else_block: else_block.as_ref(),
                        },
                        locals,
                        state,
                        loc,
                    )? {
                        Flow::Normal => {}
                        flow => return Ok(flow),
                    }
                }
                Stmt::Break(label) => return Ok(Flow::Break(label.clone())),
                Stmt::Continue(label) => return Ok(Flow::LoopContinue(label.clone())),
                Stmt::Expr(expr) => {
                    let value = self.eval_required(expr, locals, state)?;
                    if tail {
                        return Ok(Flow::Return(value));
                    }
                }
                Stmt::Block(body) => match self.exec_block_value(body, locals, state, tail)? {
                    Flow::Normal => {}
                    flow => return Ok(flow),
                },
                Stmt::Comment { .. } => {}
                _ => {
                    return Err(state.error(loc, "statement is not allowed in a const func"));
                }
            }
        }
        Ok(Flow::Normal)
    }

    fn exec_for(
        &self,
        label: Option<&str>,
        items: &[ForItem],
        blocks: ForBlocks<'_>,
        locals: &mut EvalLocals,
        state: &mut EvalState,
        loc: SourceLoc,
    ) -> Result<Flow> {
        if items.is_empty() {
            return Err(state.error(loc, "compile-time for requires an iterator"));
        }
        let mut streams = Vec::with_capacity(items.len());
        for item in items {
            streams.push(iterate(
                &self.eval_required(&item.iterable, locals, state)?,
                loc,
                state,
            )?);
        }
        let count = streams.iter().map(Vec::len).min().unwrap_or(0);
        let mut broken = false;
        for index in 0..count {
            state.tick(loc, "for iteration")?;
            for (item, stream) in items.iter().zip(&streams) {
                if let Some(pattern) = &item.pattern {
                    bind_pattern(
                        self,
                        pattern,
                        &stream[index],
                        locals,
                        BindMode {
                            mutable: false,
                            declaring: true,
                        },
                        loc,
                        state,
                    )?;
                } else if item.name != "_" {
                    locals
                        .values
                        .insert(item.name.clone(), stream[index].clone());
                    locals.mutable.remove(&item.name);
                }
            }
            match self.exec_block(blocks.body, locals, state)? {
                flow @ Flow::Return(_) => return Ok(flow),
                Flow::Break(target)
                    if target.as_deref().is_none() || target.as_deref() == label =>
                {
                    broken = true;
                    break;
                }
                Flow::LoopContinue(target)
                    if target.as_deref().is_none() || target.as_deref() == label => {}
                flow @ (Flow::Break(_) | Flow::LoopContinue(_)) => return Ok(flow),
                Flow::Normal => {}
            }
        }
        if !broken && let Some(else_block) = blocks.else_block {
            return self.exec_block(else_block, locals, state);
        }
        Ok(Flow::Normal)
    }

    fn validate_block(&self, block: &Block, locals: &mut HashSet<String>) -> Result<()> {
        for located in block {
            match &located.stmt {
                Stmt::Return(expr) => {
                    if let Some(expr) = expr {
                        self.validate_expr(expr, locals)?;
                    }
                }
                Stmt::VarDecl { name, init, .. } => {
                    if let Some(expr) = init {
                        self.validate_expr(expr, locals)?;
                    }
                    locals.insert(name.clone());
                }
                Stmt::DestructDecl { pattern, init, .. } => {
                    self.validate_expr(init, locals)?;
                    locals.extend(pattern.bound_names());
                }
                Stmt::Expr(expr) => self.validate_expr(expr, locals)?,
                Stmt::Assign {
                    target: LValue::Name(_),
                    value,
                }
                | Stmt::DestructAssign { value, .. } => self.validate_expr(value, locals)?,
                Stmt::If {
                    cond,
                    then_block,
                    elifs,
                    else_block,
                } => {
                    self.validate_expr(cond, locals)?;
                    let mut branch = locals.clone();
                    self.validate_block(then_block, &mut branch)?;
                    for (cond, body) in elifs {
                        self.validate_expr(cond, locals)?;
                        let mut branch = locals.clone();
                        self.validate_block(body, &mut branch)?;
                    }
                    if let Some(body) = else_block {
                        let mut branch = locals.clone();
                        self.validate_block(body, &mut branch)?;
                    }
                }
                Stmt::While { cond, body, .. } => {
                    self.validate_expr(cond, locals)?;
                    let mut body_locals = locals.clone();
                    self.validate_block(body, &mut body_locals)?;
                }
                Stmt::Loop { count, body, .. } => {
                    if let Some(count) = count {
                        self.validate_expr(count, locals)?;
                    }
                    let mut body_locals = locals.clone();
                    self.validate_block(body, &mut body_locals)?;
                }
                Stmt::For {
                    items,
                    body,
                    else_block,
                    ..
                } => {
                    let mut body_locals = locals.clone();
                    for item in items {
                        self.validate_expr(&item.iterable, locals)?;
                        body_locals.extend(item.bound_names());
                    }
                    self.validate_block(body, &mut body_locals)?;
                    if let Some(else_block) = else_block {
                        let mut else_locals = locals.clone();
                        self.validate_block(else_block, &mut else_locals)?;
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) | Stmt::Comment { .. } => {}
                Stmt::Block(body) => {
                    let mut inner = locals.clone();
                    self.validate_block(body, &mut inner)?;
                }
                _ => return Err(RuntimeError::msg("statement is not compile-time pure")),
            }
        }
        Ok(())
    }

    fn validate_expr(&self, expr: &Expr, locals: &HashSet<String>) -> Result<()> {
        match &expr.kind {
            ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::Bytes(_)
            | ExprKind::Var(_) => Ok(()),
            ExprKind::Tuple(items) => {
                for item in items {
                    self.validate_expr(item, locals)?;
                }
                Ok(())
            }
            ExprKind::List(items) | ExprKind::Set(items) => {
                for item in items {
                    self.validate_expr(item, locals)?;
                }
                Ok(())
            }
            ExprKind::Dict(items) => {
                for (key, value) in items {
                    self.validate_expr(key, locals)?;
                    self.validate_expr(value, locals)?;
                }
                Ok(())
            }
            ExprKind::Unary { operand, .. } => self.validate_expr(operand, locals),
            ExprKind::Binary { left, right, .. } => {
                self.validate_expr(left, locals)?;
                self.validate_expr(right, locals)
            }
            ExprKind::IfThenElse {
                cond,
                then_expr,
                else_expr,
            } => {
                self.validate_expr(cond, locals)?;
                self.validate_expr(then_expr, locals)?;
                self.validate_expr(else_expr, locals)
            }
            ExprKind::Index { object, index } => {
                self.validate_expr(object, locals)?;
                self.validate_expr(index, locals)
            }
            ExprKind::Slice {
                object,
                start,
                end,
                step,
            } => {
                self.validate_expr(object, locals)?;
                if let Some(start) = start {
                    self.validate_expr(start, locals)?;
                }
                if let Some(end) = end {
                    self.validate_expr(end, locals)?;
                }
                if let Some(step) = step {
                    self.validate_expr(step, locals)?;
                }
                Ok(())
            }
            ExprKind::Member { object, .. } => self.validate_expr(object, locals),
            ExprKind::Call { callee, args } => {
                let ExprKind::Var(name) = &callee.kind else {
                    return Err(RuntimeError::msg("dynamic call"));
                };
                let callable = if locals.contains(name) {
                    false
                } else if self.functions.contains_key(name) {
                    true
                } else if self.values.contains_key(name)
                    || self.modules.contains_key(name)
                    || self.top_bindings.contains(name)
                {
                    false
                } else {
                    const_effect::is_pure_builtin(name)
                };
                if !callable {
                    return Err(RuntimeError::msg(format!(
                        "call to runtime function `{name}`"
                    )));
                }
                for arg in args {
                    self.validate_expr(&arg.value, locals)?;
                }
                Ok(())
            }
            _ => Err(RuntimeError::msg("expression is not compile-time pure")),
        }
    }
}

impl EvalState {
    fn new() -> Self {
        Self {
            steps: MAX_CONST_STEPS,
            depth: 0,
            alloc: 0,
            nodes: 0,
            stack: Vec::new(),
            counts: HashMap::new(),
            memo: HashMap::new(),
            active: HashSet::new(),
        }
    }

    fn tick(&mut self, loc: SourceLoc, what: &str) -> Result<()> {
        self.steps = self.steps.checked_sub(1).ok_or_else(|| {
            self.error(
                loc,
                format!("compile-time evaluation step limit exceeded during {what}"),
            )
        })?;
        if let Some(frame) = self.stack.last() {
            *self.counts.entry(frame.name.clone()).or_insert(0) += 1;
        }
        Ok(())
    }

    fn enter(&mut self, name: &str, loc: SourceLoc) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_CONST_DEPTH {
            return Err(self.error(loc, "compile-time recursion depth exceeded"));
        }
        self.stack.push(Frame {
            name: name.to_string(),
            loc,
        });
        Ok(())
    }

    fn leave(&mut self) {
        self.stack.pop();
        self.depth = self.depth.saturating_sub(1);
    }

    fn charge(&mut self, bytes: usize, nodes: usize, loc: SourceLoc) -> Result<()> {
        self.alloc = self.alloc.saturating_add(bytes);
        self.nodes = self.nodes.saturating_add(nodes);
        if self.alloc > MAX_CONST_ALLOC {
            return Err(self.error(loc, "compile-time allocation limit exceeded"));
        }
        if self.nodes > MAX_CONST_NODES {
            return Err(self.error(loc, "compile-time object limit exceeded"));
        }
        Ok(())
    }

    fn charge_collection(&mut self, len: usize, loc: SourceLoc) -> Result<()> {
        self.charge(len.saturating_mul(16), len.saturating_add(1), loc)
    }

    fn error(&self, loc: SourceLoc, message: impl Into<String>) -> RuntimeError {
        let mut parts = vec![message.into()];
        if loc.line > 0 {
            parts.push(format!("at {}:{}", loc.line, loc.column));
        }
        if !self.stack.is_empty() {
            let stack = self
                .stack
                .iter()
                .rev()
                .map(|frame| {
                    format!(
                        "{}:{} in `{}`",
                        frame.loc.line, frame.loc.column, frame.name
                    )
                })
                .collect::<Vec<_>>()
                .join(" <- ");
            parts.push(format!("call stack: {stack}"));
        }
        if let Some((name, count)) = self.counts.iter().max_by_key(|(_, count)| *count)
            && *count > 1
        {
            parts.push(format!("hottest call `{name}` ({count} steps)"));
        }
        RuntimeError::msg(parts.join("; "))
    }
}

fn fingerprint_args(args: &[Value]) -> Result<String> {
    let encoded = args
        .iter()
        .map(module_interface::const_value_json)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(RuntimeError::msg)?;
    Ok(String::from_utf8(module_interface::canonical_json_bytes(
        &serde_json::Value::Array(encoded),
    ))
    .unwrap_or_default())
}

fn iterate(value: &Value, loc: SourceLoc, state: &EvalState) -> Result<Vec<Value>> {
    Ok(match value {
        Value::Tuple(values) => values.to_vec(),
        Value::Text(text) => text.chars().map(|ch| Value::Text(ch.to_string())).collect(),
        Value::Bytes(bytes) => bytes
            .iter()
            .map(|byte| Value::Num(Num::from_i64(i64::from(*byte))))
            .collect(),
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => values.to_vec(),
            FrozenValue::Set(values) => values
                .iter()
                .map(crate::value::value_key_to_value)
                .collect(),
            FrozenValue::Dict(values) => values
                .iter()
                .map(|(key, value)| {
                    Value::Tuple(Arc::from(
                        vec![crate::value::value_key_to_value(key), value.clone()]
                            .into_boxed_slice(),
                    ))
                })
                .collect(),
        },
        _ => {
            return Err(state.error(
                loc,
                "compile-time for can iterate tuple, text, bytes, or frozen collections",
            ));
        }
    })
}

fn bind_pattern(
    cx: &ConstContext,
    pattern: &DestructPattern,
    value: &Value,
    locals: &mut EvalLocals,
    mode: BindMode,
    loc: SourceLoc,
    state: &mut EvalState,
) -> Result<()> {
    match pattern {
        DestructPattern::Name(name) => bind_name(
            name,
            value.clone(),
            locals,
            mode.mutable,
            mode.declaring,
            loc,
            state,
        ),
        DestructPattern::Discard => Ok(()),
        DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
            let items = sequence_items(value, loc, state)?;
            bind_elems(cx, elems, &items, locals, mode, loc, state)
        }
        DestructPattern::Dict { entries, rest } => {
            let owned: Vec<(ValueKey, Value)> = match value {
                Value::Dict(dict) => dict
                    .borrow()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
                Value::Frozen(frozen) => match frozen.as_ref() {
                    FrozenValue::Dict(items) => items.to_vec(),
                    _ => {
                        return Err(state.error(
                            loc,
                            format!(
                                "compile-time object destructuring expects dict, got {}",
                                value.type_name()
                            ),
                        ));
                    }
                },
                other => {
                    return Err(state.error(
                        loc,
                        format!(
                            "compile-time object destructuring expects dict, got {}",
                            other.type_name()
                        ),
                    ));
                }
            };
            // ValueKey 快照含只读定义的 Arc；VariantKey 的 Eq/Hash 只按定义身份与值内容，
            // 不依赖定义内部可变状态，作为集合键安全。
            #[allow(clippy::mutable_key_type)]
            let mut used = HashSet::new();
            for entry in entries {
                let key = ValueKey::Text(entry.key.clone());
                let value = if let Some((_, value)) =
                    owned.iter().find(|(candidate, _)| candidate == &key)
                {
                    value.clone()
                } else if let Some(default) = &entry.default {
                    cx.eval_required(default, locals, state)?
                } else {
                    return Err(state.error(
                        loc,
                        format!("object destructuring: missing required key `{}`", entry.key),
                    ));
                };
                used.insert(key);
                bind_name(
                    &entry.binding,
                    value,
                    locals,
                    mode.mutable,
                    mode.declaring,
                    loc,
                    state,
                )?;
            }
            if let Some(rest) = rest {
                let remaining: Vec<_> = owned
                    .into_iter()
                    .filter(|(key, _)| !used.contains(key))
                    .collect();
                bind_name(
                    rest,
                    Value::Frozen(Arc::new(FrozenValue::Dict(Arc::from(
                        remaining.into_boxed_slice(),
                    )))),
                    locals,
                    mode.mutable,
                    mode.declaring,
                    loc,
                    state,
                )?;
            }
            Ok(())
        }
    }
}

fn bind_elems(
    cx: &ConstContext,
    elems: &[DestructElem],
    items: &[Value],
    locals: &mut EvalLocals,
    mode: BindMode,
    loc: SourceLoc,
    state: &mut EvalState,
) -> Result<()> {
    let rest = elems
        .iter()
        .position(|elem| matches!(elem, DestructElem::Rest(_) | DestructElem::RestDiscard));
    if let Some(rest_at) = rest {
        let after = elems.len() - rest_at - 1;
        if items.len() < rest_at + after {
            return Err(state.error(loc, "compile-time destructuring length mismatch"));
        }
        for (elem, value) in elems[..rest_at].iter().zip(items) {
            bind_elem(cx, elem, value, locals, mode, loc, state)?;
        }
        let rest_values = items[rest_at..items.len() - after].to_vec();
        match &elems[rest_at] {
            DestructElem::Rest(name) => bind_name(
                name,
                Value::Frozen(Arc::new(FrozenValue::List(rest_values.into()))),
                locals,
                mode.mutable,
                mode.declaring,
                loc,
                state,
            )?,
            DestructElem::RestDiscard => {}
            DestructElem::Pat(_) => {}
        }
        for (elem, value) in elems[rest_at + 1..]
            .iter()
            .zip(&items[items.len() - after..])
        {
            bind_elem(cx, elem, value, locals, mode, loc, state)?;
        }
        return Ok(());
    }
    if elems.len() != items.len() {
        return Err(state.error(loc, "compile-time destructuring length mismatch"));
    }
    for (elem, value) in elems.iter().zip(items) {
        bind_elem(cx, elem, value, locals, mode, loc, state)?;
    }
    Ok(())
}

fn bind_elem(
    cx: &ConstContext,
    elem: &DestructElem,
    value: &Value,
    locals: &mut EvalLocals,
    mode: BindMode,
    loc: SourceLoc,
    state: &mut EvalState,
) -> Result<()> {
    match elem {
        DestructElem::Pat(pattern) => bind_pattern(cx, pattern, value, locals, mode, loc, state),
        DestructElem::Rest(name) => bind_name(
            name,
            value.clone(),
            locals,
            mode.mutable,
            mode.declaring,
            loc,
            state,
        ),
        DestructElem::RestDiscard => Ok(()),
    }
}

fn bind_name(
    name: &str,
    value: Value,
    locals: &mut EvalLocals,
    mutable: bool,
    declaring: bool,
    loc: SourceLoc,
    state: &EvalState,
) -> Result<()> {
    if !declaring {
        if !locals.values.contains_key(name) {
            return Err(state.error(
                loc,
                format!("cannot assign to unbound name `{name}` in const func"),
            ));
        }
        if !locals.mutable.contains(name) {
            return Err(state.error(
                loc,
                format!("cannot assign to immutable binding `{name}` in const func"),
            ));
        }
    }
    locals.values.insert(name.to_string(), value);
    if mutable {
        locals.mutable.insert(name.to_string());
    } else {
        locals.mutable.remove(name);
    }
    Ok(())
}

fn check_const_contract(
    value: &Value,
    annotation: &Expr,
    label: &str,
    loc: SourceLoc,
    state: &EvalState,
) -> Result<()> {
    let ty = crate::types::static_type_value_from_expr(annotation).ok_or_else(|| {
        state.error(
            loc,
            format!("{label}: type annotation is not compile-time static"),
        )
    })?;
    let vm = crate::vm::Vm::new();
    if let Some(detail) = crate::types::type_check_error(&vm, value, &ty) {
        return Err(state.error(loc, format!("{label}: {detail}")));
    }
    Ok(())
}

fn sequence_items(value: &Value, loc: SourceLoc, state: &EvalState) -> Result<Vec<Value>> {
    match value {
        Value::Tuple(values) => Ok(values.to_vec()),
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => Ok(values.to_vec()),
            _ => Err(state.error(
                loc,
                "compile-time destructuring requires a tuple or frozen list",
            )),
        },
        _ => Err(state.error(
            loc,
            "compile-time destructuring requires a tuple or frozen list",
        )),
    }
}

fn index_value(object: &Value, index: &Value, loc: SourceLoc, state: &EvalState) -> Result<Value> {
    match object {
        Value::Tuple(values) => at_index(values, index, loc, state).cloned(),
        Value::Text(text) => {
            let chars: Vec<char> = text.chars().collect();
            Ok(Value::Text(
                at_index(&chars, index, loc, state)?.to_string(),
            ))
        }
        Value::Bytes(bytes) => Ok(Value::Num(Num::from_i64(i64::from(*at_index(
            bytes.as_slice(),
            index,
            loc,
            state,
        )?)))),
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => at_index(values, index, loc, state).cloned(),
            FrozenValue::Dict(values) => {
                let key = ValueKey::from_value(index)?;
                values
                    .iter()
                    .find(|(candidate, _)| candidate == &key)
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| state.error(loc, "compile-time key not found"))
            }
            FrozenValue::Set(_) => Err(state.error(loc, "compile-time set is not indexable")),
        },
        _ => Err(state.error(loc, "value is not compile-time indexable")),
    }
}

fn at_index<'a, T>(
    items: &'a [T],
    index: &Value,
    loc: SourceLoc,
    state: &EvalState,
) -> Result<&'a T> {
    let Value::Num(index) = index else {
        return Err(state.error(loc, "compile-time index must be an integer"));
    };
    let index = index
        .to_i64()
        .ok_or_else(|| state.error(loc, "compile-time index must fit in i64"))?;
    let len = items.len() as i64;
    let at = if index < 0 { len + index } else { index };
    items
        .get(usize::try_from(at).unwrap_or(usize::MAX))
        .ok_or_else(|| state.error(loc, "compile-time index out of range"))
}

fn slice_value(
    object: &Value,
    start: Option<&Value>,
    end: Option<&Value>,
    step: Option<&Value>,
    loc: SourceLoc,
    state: &EvalState,
) -> Result<Value> {
    let step = optional_index(step, loc, state)?.unwrap_or(1);
    if step == 0 {
        return Err(state.error(loc, "compile-time slice step cannot be 0"));
    }
    match object {
        Value::Tuple(values) => {
            let sliced = slice_items(values, start, end, step, loc, state)?;
            Ok(Value::Tuple(Arc::from(sliced.into_boxed_slice())))
        }
        Value::Text(text) => {
            let chars: Vec<char> = text.chars().collect();
            let sliced = slice_items(&chars, start, end, step, loc, state)?;
            Ok(Value::Text(sliced.into_iter().collect()))
        }
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => {
                let sliced = slice_items(values, start, end, step, loc, state)?;
                Ok(Value::Frozen(Arc::new(FrozenValue::List(sliced.into()))))
            }
            _ => Err(state.error(loc, "compile-time slice requires a list or tuple")),
        },
        _ => Err(state.error(loc, "value is not compile-time sliceable")),
    }
}

fn slice_items<T: Clone>(
    items: &[T],
    start: Option<&Value>,
    end: Option<&Value>,
    step: i64,
    loc: SourceLoc,
    state: &EvalState,
) -> Result<Vec<T>> {
    let len = items.len() as i64;
    let start = optional_index(start, loc, state)?.unwrap_or(if step > 0 { 0 } else { len - 1 });
    let end = optional_index(end, loc, state)?.unwrap_or(if step > 0 { len } else { -len - 1 });
    let start = normalize_bound(start, len);
    let end = normalize_bound(end, len);
    let mut out = Vec::new();
    let mut index = start;
    while if step > 0 { index < end } else { index > end } {
        if let Ok(at) = usize::try_from(index)
            && let Some(item) = items.get(at)
        {
            out.push(item.clone());
        }
        index += step;
    }
    Ok(out)
}

fn optional_index(value: Option<&Value>, loc: SourceLoc, state: &EvalState) -> Result<Option<i64>> {
    match value {
        None | Some(Value::None) => Ok(None),
        Some(Value::Num(num)) => num
            .to_i64()
            .map(Some)
            .ok_or_else(|| state.error(loc, "compile-time slice bound must fit in i64")),
        Some(_) => Err(state.error(loc, "compile-time slice bound must be an integer")),
    }
}

fn normalize_bound(index: i64, len: i64) -> i64 {
    if index < 0 {
        (len + index).max(0)
    } else {
        index.min(len)
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::None => false,
        Value::Bool(value) => *value,
        Value::Num(value) => !value.is_zero(),
        Value::Text(value) => !value.is_empty(),
        Value::List(value) => !value.borrow().is_empty(),
        Value::Tuple(value) => !value.is_empty(),
        Value::Bytes(value) => !value.is_empty(),
        Value::Frozen(value) => match value.as_ref() {
            FrozenValue::List(value) => !value.is_empty(),
            FrozenValue::Dict(value) => !value.is_empty(),
            FrozenValue::Set(value) => !value.is_empty(),
        },
        _ => true,
    }
}

fn eval_binary(op: BinaryOp, left: &Value, right: &Value) -> Result<Value> {
    Ok(match op {
        BinaryOp::Add => left.add(right)?,
        BinaryOp::Sub => left.sub(right)?,
        BinaryOp::Mul => left.mul(right)?,
        BinaryOp::Div => left.div(right)?,
        BinaryOp::Mod => left.rem(right)?,
        BinaryOp::Pow => left.pow(right)?,
        BinaryOp::BitAnd => left.bitand(right)?,
        BinaryOp::BitOr => left.bitor(right)?,
        BinaryOp::BitXor => left.bitxor(right)?,
        BinaryOp::LShift => left.lshift(right)?,
        BinaryOp::RShift => left.rshift(right)?,
        BinaryOp::Eq => Value::Bool(left.eq(right)?),
        BinaryOp::Ne => Value::Bool(!left.eq(right)?),
        BinaryOp::Is => Value::Bool(left.identical(right)),
        BinaryOp::IsNot => Value::Bool(!left.identical(right)),
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            let ord = compare_values(left, right)?;
            Value::Bool(match op {
                BinaryOp::Lt => ord.is_lt(),
                BinaryOp::Le => ord.is_le(),
                BinaryOp::Gt => ord.is_gt(),
                BinaryOp::Ge => ord.is_ge(),
                _ => unreachable!(),
            })
        }
        BinaryOp::And | BinaryOp::Or => right.clone(),
        BinaryOp::In => Value::Bool(const_effect::value_in(left, right)?),
    })
}

#[derive(Default)]
struct ProgramBindings {
    top_level: HashSet<String>,
    all: HashSet<String>,
}

impl ProgramBindings {
    fn bind_name(&mut self, name: &str, top_level: bool) {
        self.all.insert(name.to_string());
        if top_level {
            self.top_level.insert(name.to_string());
        }
    }

    fn bind_destruct(&mut self, pattern: &DestructPattern, top_level: bool) {
        for name in pattern.bound_names() {
            self.bind_name(&name, top_level);
        }
    }

    fn bind_param(&mut self, param: &FuncParam, top_level: bool) {
        for name in param.bound_names() {
            self.bind_name(&name, top_level);
        }
    }

    fn bind_for_item(&mut self, item: &ForItem, top_level: bool) {
        for name in item.bound_names() {
            self.bind_name(&name, top_level);
        }
    }
}

fn collect_program_bindings(program: &Program) -> ProgramBindings {
    let mut bindings = ProgramBindings::default();
    for located in &program.stmts {
        collect_stmt_bindings(&located.stmt, &mut bindings, true);
    }
    bindings
}

fn collect_block_bindings(block: &Block, out: &mut ProgramBindings) {
    for located in block {
        collect_stmt_bindings(&located.stmt, out, false);
    }
}

fn collect_stmt_bindings(stmt: &Stmt, out: &mut ProgramBindings, top_level: bool) {
    match stmt {
        Stmt::VarDecl { name, init, .. } => {
            out.bind_name(name, top_level);
            if let Some(init) = init {
                collect_expr_bindings(init, out, false);
            }
        }
        Stmt::DestructDecl { pattern, init, .. } => {
            out.bind_destruct(pattern, top_level);
            collect_destruct_defaults(pattern, out);
            collect_expr_bindings(init, out, false);
        }
        Stmt::Assign { target, value } => {
            collect_lvalue_bindings(target, out);
            collect_expr_bindings(value, out, false);
        }
        Stmt::DestructAssign { pattern, value } => {
            out.bind_destruct(pattern, false);
            collect_destruct_defaults(pattern, out);
            collect_expr_bindings(value, out, false);
        }
        Stmt::FuncDecl {
            name,
            params,
            body,
            decorators,
            return_type,
            return_wrapper,
            descriptors,
            ..
        } => {
            out.bind_name(name, top_level);
            for param in params {
                out.bind_param(param, false);
                if let Some(expr) = &param.type_expr {
                    collect_expr_bindings(expr, out, false);
                }
                if let Some(expr) = &param.default_expr {
                    collect_expr_bindings(expr, out, false);
                }
            }
            for decorator in decorators {
                collect_expr_bindings(decorator, out, false);
            }
            if let Some(expr) = return_type {
                collect_expr_bindings(expr, out, false);
            }
            if let Some(expr) = return_wrapper {
                collect_expr_bindings(expr, out, false);
            }
            for descriptor in descriptors {
                for arg in &descriptor.args {
                    collect_expr_bindings(arg, out, false);
                }
            }
            collect_block_bindings(body, out);
        }
        Stmt::ProtocolDecl { name, members, .. } => {
            out.bind_name(name, top_level);
            for member in members {
                match member {
                    ProtocolMember::Method {
                        params,
                        return_type,
                        ..
                    } => {
                        for param in params {
                            out.bind_param(param, false);
                            if let Some(expr) = &param.type_expr {
                                collect_expr_bindings(expr, out, false);
                            }
                            if let Some(expr) = &param.default_expr {
                                collect_expr_bindings(expr, out, false);
                            }
                        }
                        if let Some(expr) = return_type {
                            collect_expr_bindings(expr, out, false);
                        }
                    }
                    ProtocolMember::Field { type_expr, .. } => {
                        if let Some(expr) = type_expr {
                            collect_expr_bindings(expr, out, false);
                        }
                    }
                }
            }
        }
        Stmt::Return(Some(expr)) | Stmt::Yield(Some(expr)) | Stmt::Throw(expr) => {
            collect_expr_bindings(expr, out, false);
        }
        Stmt::YieldFrom(expr) => collect_expr_bindings(expr, out, false),
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            collect_expr_bindings(cond, out, false);
            collect_block_bindings(then_block, out);
            for (cond, body) in elifs {
                collect_expr_bindings(cond, out, false);
                collect_block_bindings(body, out);
            }
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
        Stmt::While { cond, body, .. } => {
            collect_expr_bindings(cond, out, false);
            collect_block_bindings(body, out);
        }
        Stmt::Loop { count, body, .. } => {
            if let Some(count) = count {
                collect_expr_bindings(count, out, false);
            }
            collect_block_bindings(body, out);
        }
        Stmt::For {
            items,
            body,
            else_block,
            ..
        } => {
            collect_for_items_bindings(items, out);
            collect_block_bindings(body, out);
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
        Stmt::Defer(body) => collect_block_bindings(body, out),
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            collect_block_bindings(body, out);
            for catch in catches {
                if let CatchPattern::Bind { name, .. } = &catch.pattern {
                    out.bind_name(name, false);
                }
                collect_block_bindings(&catch.body, out);
            }
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            collect_expr_bindings(subject, out, false);
            for case in cases {
                collect_pattern_bindings(&case.pattern, out);
                collect_block_bindings(&case.body, out);
            }
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
        Stmt::Del(target) => collect_del_bindings(target, out),
        Stmt::With {
            context,
            alias,
            body,
        } => {
            collect_expr_bindings(context, out, false);
            if let Some(alias) = alias {
                out.bind_destruct(alias, false);
                collect_destruct_defaults(alias, out);
            }
            collect_block_bindings(body, out);
        }
        Stmt::Import { alias, .. } => {
            if let Some(alias) = alias {
                out.bind_name(alias, top_level);
            }
        }
        Stmt::Use { items, .. } => {
            for item in items {
                let bound = item.alias.as_deref().unwrap_or(&item.name);
                out.bind_name(bound, top_level);
            }
        }
        Stmt::StructDecl {
            name,
            fields,
            methods,
            layout,
            ..
        } => {
            out.bind_name(name, top_level);
            for field in fields {
                if let Some(expr) = &field.type_expr {
                    collect_expr_bindings(expr, out, false);
                }
                if let Some(expr) = &field.default_expr {
                    collect_expr_bindings(expr, out, false);
                }
            }
            for method in methods {
                for param in &method.params {
                    out.bind_param(param, false);
                    if let Some(expr) = &param.type_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                    if let Some(expr) = &param.default_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                }
                if let Some(expr) = &method.return_type {
                    collect_expr_bindings(expr, out, false);
                }
                if let Some(expr) = &method.return_wrapper {
                    collect_expr_bindings(expr, out, false);
                }
                collect_block_bindings(&method.body, out);
            }
            if let Some(expr) = layout {
                collect_expr_bindings(expr, out, false);
            }
        }
        Stmt::MacroDecl {
            name,
            param_name,
            body,
            ..
        } => {
            out.bind_name(name, top_level);
            out.bind_name(param_name, false);
            collect_block_bindings(body, out);
        }
        Stmt::FriendFuncDecl {
            name,
            params,
            body,
            return_type,
            return_wrapper,
            ..
        } => {
            out.bind_name(name, top_level);
            if let Some(params) = params {
                for param in params {
                    out.bind_param(param, false);
                    if let Some(expr) = &param.type_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                    if let Some(expr) = &param.default_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                }
            }
            if let Some(expr) = return_type {
                collect_expr_bindings(expr, out, false);
            }
            if let Some(expr) = return_wrapper {
                collect_expr_bindings(expr, out, false);
            }
            if let Some(body) = body {
                collect_block_bindings(body, out);
            }
        }
        Stmt::EnumDecl {
            name,
            members,
            methods,
            ..
        } => {
            out.bind_name(name, top_level);
            for member in members {
                if let Some(expr) = &member.value {
                    collect_expr_bindings(expr, out, false);
                }
            }
            for method in methods {
                for param in &method.params {
                    out.bind_param(param, false);
                    if let Some(expr) = &param.type_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                    if let Some(expr) = &param.default_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                }
                collect_block_bindings(&method.body, out);
            }
        }
        Stmt::VariantDecl { name, cases, .. } => {
            out.bind_name(name, top_level);
            for case in cases {
                for field in &case.fields {
                    if let Some(expr) = &field.type_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                    if let Some(expr) = &field.default_expr {
                        collect_expr_bindings(expr, out, false);
                    }
                }
            }
        }
        Stmt::Expr(expr) => collect_expr_bindings(expr, out, top_level),
        Stmt::Block(body) => collect_block_bindings(body, out),
        Stmt::Return(None)
        | Stmt::Yield(None)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Comment { .. } => {}
    }
}

fn collect_for_items_bindings(items: &[ForItem], out: &mut ProgramBindings) {
    for item in items {
        out.bind_for_item(item, false);
        collect_expr_bindings(&item.iterable, out, false);
    }
}

fn collect_destruct_defaults(pattern: &DestructPattern, out: &mut ProgramBindings) {
    match pattern {
        DestructPattern::Name(_) | DestructPattern::Discard => {}
        DestructPattern::Tuple(items) | DestructPattern::List(items) => {
            for item in items {
                if let DestructElem::Pat(pattern) = item {
                    collect_destruct_defaults(pattern, out);
                }
            }
        }
        DestructPattern::Dict { entries, .. } => {
            for entry in entries {
                if let Some(default) = &entry.default {
                    collect_expr_bindings(default, out, false);
                }
            }
        }
    }
}

fn collect_pattern_bindings(pattern: &Pattern, out: &mut ProgramBindings) {
    match pattern {
        Pattern::Destruct(pattern) => {
            out.bind_destruct(pattern, false);
            collect_destruct_defaults(pattern, out);
        }
        Pattern::Bind(name) => out.bind_name(name, false),
        Pattern::Value(expr) => collect_expr_bindings(expr, out, false),
        Pattern::List(items) | Pattern::Tuple(items) => {
            for item in items {
                match item {
                    PatternElem::Bind(name) => out.bind_name(name, false),
                    PatternElem::Nested(pattern) => collect_pattern_bindings(pattern, out),
                    PatternElem::Value(expr) => collect_expr_bindings(expr, out, false),
                }
            }
        }
        Pattern::Struct { fields, .. } => {
            for field in fields {
                out.bind_name(field, false);
            }
        }
        Pattern::Or(patterns) => {
            for pattern in patterns {
                collect_pattern_bindings(pattern, out);
            }
        }
        Pattern::Call { args, .. } => {
            for pattern in args {
                collect_pattern_bindings(pattern, out);
            }
        }
    }
}

fn collect_lvalue_bindings(target: &LValue, out: &mut ProgramBindings) {
    match target {
        LValue::Name(_) => {}
        LValue::Member { object, .. } => collect_expr_bindings(object, out, false),
        LValue::Index { object, index } => {
            collect_expr_bindings(object, out, false);
            collect_expr_bindings(index, out, false);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            collect_expr_bindings(object, out, false);
            for bound in [start, end, step].into_iter().flatten() {
                collect_expr_bindings(bound, out, false);
            }
        }
    }
}

fn collect_del_bindings(target: &DelTarget, out: &mut ProgramBindings) {
    match target {
        DelTarget::Name(_) => {}
        DelTarget::Member { object, .. } => collect_expr_bindings(object, out, false),
        DelTarget::Index { object, index } => {
            collect_expr_bindings(object, out, false);
            collect_expr_bindings(index, out, false);
        }
    }
}

fn collect_expr_bindings(expr: &Expr, out: &mut ProgramBindings, top_level: bool) {
    match &expr.kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Bytes(_)
        | ExprKind::Var(_)
        | ExprKind::Placeholder
        | ExprKind::Suspend
        | ExprKind::MacroCall { .. }
        | ExprKind::Const(_) => {}
        ExprKind::FString(parts) => {
            for part in parts {
                match part {
                    FStringPart::Text(_) => {}
                    FStringPart::Expr(expr) | FStringPart::Formatted { expr, .. } => {
                        collect_expr_bindings(expr, out, false);
                    }
                }
            }
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Await { operand } => collect_expr_bindings(operand, out, false),
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            collect_expr_bindings(left, out, false);
            collect_expr_bindings(right, out, false);
        }
        ExprKind::Call { callee, args } => {
            collect_expr_bindings(callee, out, false);
            for arg in args {
                collect_expr_bindings(&arg.value, out, false);
            }
        }
        ExprKind::Member { object, .. } => collect_expr_bindings(object, out, false),
        ExprKind::Index { object, index } => {
            collect_expr_bindings(object, out, false);
            collect_expr_bindings(index, out, false);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            collect_expr_bindings(object, out, false);
            for bound in [start, end, step].into_iter().flatten() {
                collect_expr_bindings(bound, out, false);
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            collect_expr_bindings(type_expr, out, false);
            collect_expr_bindings(value, out, false);
        }
        ExprKind::List(items)
        | ExprKind::Set(items)
        | ExprKind::Tuple(items)
        | ExprKind::ParBlock { exprs: items } => {
            for item in items {
                collect_expr_bindings(item, out, false);
            }
        }
        ExprKind::Dict(entries) => {
            for (key, value) in entries {
                collect_expr_bindings(key, out, false);
                collect_expr_bindings(value, out, false);
            }
        }
        ExprKind::ListComp {
            elem,
            items,
            guards,
        }
        | ExprKind::SetComp {
            elem,
            items,
            guards,
        }
        | ExprKind::GeneratorExp {
            elem,
            items,
            guards,
        } => {
            collect_expr_bindings(elem, out, false);
            collect_for_items_bindings(items, out);
            for guard in guards {
                collect_expr_bindings(guard, out, false);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            collect_expr_bindings(key, out, false);
            collect_expr_bindings(value, out, false);
            collect_for_items_bindings(items, out);
            for guard in guards {
                collect_expr_bindings(guard, out, false);
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            collect_expr_bindings(cond, out, false);
            collect_expr_bindings(then_expr, out, false);
            collect_expr_bindings(else_expr, out, false);
        }
        ExprKind::ParFor { items, body } => {
            collect_for_items_bindings(items, out);
            collect_block_bindings(body, out);
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                if let Some(bind) = &case.bind {
                    out.bind_name(bind, false);
                }
                collect_expr_bindings(&case.event, out, false);
                collect_block_bindings(&case.body, out);
            }
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
        ExprKind::NamedAssign { name, value } => {
            out.bind_name(name, top_level);
            collect_expr_bindings(value, out, false);
        }
        ExprKind::DoFunc {
            params,
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            for param in params {
                out.bind_param(param, false);
                if let Some(expr) = &param.type_expr {
                    collect_expr_bindings(expr, out, false);
                }
                if let Some(expr) = &param.default_expr {
                    collect_expr_bindings(expr, out, false);
                }
            }
            if let Some(expr) = return_type {
                collect_expr_bindings(expr, out, false);
            }
            if let Some(expr) = return_wrapper {
                collect_expr_bindings(expr, out, false);
            }
            collect_block_bindings(body, out);
        }
        ExprKind::Quote {
            hygienic_names,
            placeholders,
            body,
        }
        | ExprKind::QuoteToken {
            hygienic_names,
            placeholders,
            body,
            ..
        } => {
            for name in hygienic_names.iter().chain(placeholders) {
                out.bind_name(name, false);
            }
            collect_block_bindings(body, out);
        }
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            collect_expr_bindings(subject, out, false);
            for case in cases {
                collect_pattern_bindings(&case.pattern, out);
                collect_block_bindings(&case.body, out);
            }
            if let Some(body) = else_block {
                collect_block_bindings(body, out);
            }
        }
    }
}
