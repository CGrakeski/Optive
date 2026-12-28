use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::Result;
use crate::ast::{
    BinaryOp, Block, CallArg, CatchClause, CatchPattern, DelTarget, DestructElem, DestructPattern,
    EnumMemberDecl, EnumMethodDecl, Expr, ExprKind, FStringPart, ForItem, FuncParam, LValue,
    LocatedStmt, MatchCase, ModuleRef, Pattern, PatternElem, Program, RET_WRAPPER_VAL, SelectCase,
    SourceLoc, Stmt, UnaryOp, VariantCaseDecl, Visibility,
};
use crate::error::RuntimeError;
use crate::free_vars;
use crate::monomorph;
use crate::opcode::{
    Codegen, CompiledProgram, FunctionObject, GenericFunctionTemplate, Instruction, MacroObject,
};
use crate::protocol::{self, TypeCheckContext};
use crate::runtime_ast;
use crate::types::type_value_display;
use crate::value::{FieldTypeInfo, Num, StructDef, Value};

use crate::shared::Shared;

mod concurrency;
mod expressions;
mod functions;
mod helpers;
mod match_patterns;
mod statements;

use helpers::{
    collect_assigned_names, const_default_value, destruct_bound_names, select_sleep_seconds_expr,
    split_destruct_elems,
};

#[derive(Clone, Copy)]
enum CompKind {
    List,
    Set,
    Dict,
}

/// 编译期打开的 try/with，供 return/break/continue 补发清理。
#[derive(Clone)]
enum OpenHandler {
    Try,
    With { ctx: String, runtime_scope: bool },
    Defer { body: Block },
}

pub struct Generator {
    codegen: Codegen,
    program: CompiledProgram,
    loop_break_labels: Vec<usize>,
    loop_continue_labels: Vec<usize>,
    /// Source labels for active loops, aligned with the loop jump stacks.
    loop_names: Vec<Option<String>>,
    /// 进入循环时 `handler_stack.len()`，break/continue 只清到该深度。
    loop_handler_depths: Vec<usize>,
    /// 与 break/continue 标签对齐：计数 `loop` 在栈上压了倒计时器。
    loop_owns_stack_counter: Vec<bool>,
    /// `for` keeps an iterator frame on the VM stack until its end label.
    loop_owns_iterator: Vec<bool>,
    /// 当前词法位置仍打开的 try/with（innermost last）。
    handler_stack: Vec<OpenHandler>,
    type_env: Vec<HashMap<String, (Expr, bool)>>,
    macro_depth: usize,
    match_expr_ends: Vec<usize>,
    local_slots: Option<HashMap<String, usize>>,
    next_local_slot: usize,
    /// 顶层已 `NewVar` 过的临时名，避免每次 `emit_store_temp` 重复建名。
    declared_temps: HashSet<String>,
    global_index: FxHashMap<String, usize>,
    next_global_sym: usize,
    codegen_error: Option<RuntimeError>,
    current_func: Option<String>,
    block_depth: usize,
    captured_names: HashSet<String>,
    current_return_wrapper: Option<Expr>,
    /// 正在编译生成器函数体（`yield` / `return expr` 语义不同）。
    yielding: bool,
    /// 脚本 `{ }` 内已 `let`/`var` 的名字；这些名遮住未逃逸快局部。
    block_shadows: Vec<HashSet<String>>,
    /// 脚本顶层块内声明过的名字（用于判断是否需提升为脚本全局）。
    block_declared: HashSet<String>,
    /// 嵌套闭包引用到的自由名；与 `block_declared` 交集决定顶层块内绑定的提升。
    escaped_block_names: HashSet<String>,
    /// `import std.math.{ range [as alias] }` 引入的 range 本地别名。
    std_range_aliases: HashSet<String>,
    const_context: Arc<crate::compiler::const_eval::ConstContext>,
}

struct CompileFnExtras<'a> {
    return_type: Option<&'a Expr>,
    return_strong: bool,
    return_wrapper: Option<Expr>,
    captured_names: HashSet<String>,
    is_generator: bool,
    display_name: Option<String>,
}

impl Generator {
    fn function_display_name(
        &self,
        descriptors: &[crate::ast::FunctionDescriptor],
    ) -> Result<Option<String>> {
        let Some(descriptor) = descriptors
            .iter()
            .find(|descriptor| descriptor.name == "display_as")
        else {
            return Ok(None);
        };
        let argument = descriptor.args.first().ok_or_else(|| {
            RuntimeError::msg("function descriptor `display_as` expects 1 argument")
        })?;
        let value = self.const_context.try_eval(argument)?.ok_or_else(|| {
            RuntimeError::msg("function descriptor `display_as` requires a compile-time string")
        })?;
        match value {
            Value::Text(text) => Ok(Some(text)),
            other => Err(RuntimeError::type_err(format!(
                "function descriptor `display_as` requires text, got {}",
                other.type_name()
            ))),
        }
    }

    fn loop_index(&self, label: Option<&str>, keyword: &str) -> Result<usize> {
        if let Some(label) = label {
            self.loop_names
                .iter()
                .rposition(|name| name.as_deref() == Some(label))
                .ok_or_else(|| {
                    RuntimeError::msg(format!("unknown loop label '{label}' for {keyword}"))
                })
        } else {
            self.loop_names
                .len()
                .checked_sub(1)
                .ok_or_else(|| RuntimeError::msg(format!("{keyword} outside loop")))
        }
    }

    #[must_use]
    pub fn new() -> Self {
        Self {
            codegen: Codegen::new(),
            program: CompiledProgram::new(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_names: Vec::new(),
            loop_handler_depths: Vec::new(),
            loop_owns_stack_counter: Vec::new(),
            loop_owns_iterator: Vec::new(),
            handler_stack: Vec::new(),
            type_env: vec![HashMap::new()],
            macro_depth: 0,
            match_expr_ends: Vec::new(),
            local_slots: None,
            next_local_slot: 0,
            declared_temps: HashSet::new(),
            global_index: FxHashMap::default(),
            next_global_sym: 0,
            codegen_error: None,
            current_func: None,
            block_depth: 0,
            captured_names: HashSet::new(),
            current_return_wrapper: None,
            yielding: false,
            block_shadows: Vec::new(),
            block_declared: HashSet::new(),
            escaped_block_names: HashSet::new(),
            std_range_aliases: HashSet::new(),
            const_context: Arc::new(crate::compiler::const_eval::ConstContext::default()),
        }
    }

    fn global_slot(&mut self, name: &str) -> usize {
        if let Some(&slot) = self.global_index.get(name) {
            self.ensure_global_name_at(slot, name);
            return slot;
        }
        let slot = self.next_global_sym;
        self.next_global_sym += 1;
        self.global_index.insert(name.to_string(), slot);
        self.ensure_global_name_at(slot, name);
        slot
    }

    /// 保证 `program.global_names[slot] == name`。
    /// 子编译器会克隆父级 `global_index`，但 `fresh_subprogram` 的 `global_names` 为空；
    /// 若不回填，函数 `module_env` 会缺名，`LoadGlobal` 下标就会错位。
    fn ensure_global_name_at(&mut self, slot: usize, name: &str) {
        if slot >= self.program.global_names.len() {
            self.program.global_names.resize(slot + 1, String::new());
        }
        let existing = &self.program.global_names[slot];
        if existing.is_empty() {
            self.program.global_names[slot] = name.to_string();
        } else if existing != name {
            // 不变量：同一槽只能有一个名字。静默保留旧名会导致 Store/Load 绑错导出。
            self.codegen_error.get_or_insert_with(|| {
                RuntimeError::msg(format!(
                    "compile error: global slot {slot} claimed by both `{existing}` and `{name}`"
                ))
            });
        }
    }

    fn is_self_call(&self, callee: &Expr) -> bool {
        match (self.current_func.as_deref(), &callee.kind) {
            (Some(func), ExprKind::Var(name)) => func == name.as_str(),
            _ => false,
        }
    }

    fn current_func_has_flexible_params(&self) -> bool {
        let Some(name) = self.current_func.as_deref() else {
            return false;
        };
        self.program.functions.get(name).is_some_and(|f| {
            f.variadic_param_index.is_some()
                || f.kwvariadic_param_index.is_some()
                || f.defaults.iter().any(std::option::Option::is_some)
                || f.params.iter().any(|p| p.default_expr.is_some())
        })
    }

    fn emit_function_value_with_defaults(
        &mut self,
        params: &[FuncParam],
        func: FunctionObject,
    ) -> Result<()> {
        let default_exprs: Vec<&Expr> = params
            .iter()
            .filter_map(|p| p.default_expr.as_ref())
            .collect();
        if default_exprs.is_empty() {
            self.codegen
                .emit(Instruction::Push(Value::Function(Arc::new(func))));
        } else {
            for expr in &default_exprs {
                self.gen_expr(expr)?;
            }
            self.codegen.emit(Instruction::VecNew(default_exprs.len()));
            self.codegen
                .emit(Instruction::Push(Value::Function(Arc::new(func))));
            self.codegen
                .emit(Instruction::Load("__attach_defaults__".into()));
            self.codegen.emit(Instruction::Call { argc: 2 });
        }
        // 定义处绑定类型注解（须为类型；未绑定名在此失败）。
        self.codegen.emit(Instruction::ResolveFuncTypes);
        Ok(())
    }

    /// 暂存栈上的 `args`/`kwargs`，对其一做原地修改后再压回栈。
    /// `mutate_args == true` 时修改 args 列表，否则修改 kwargs 字典。
    fn with_call_arg_temps(
        &mut self,
        mutate_args: bool,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let args_tmp = self.codegen.fresh_temp("__call_args");
        let kw_tmp = self.codegen.fresh_temp("__call_kwargs");
        self.emit_store_temp(&kw_tmp);
        self.emit_store_temp(&args_tmp);
        if mutate_args {
            self.emit_load_temp(&args_tmp);
        } else {
            self.emit_load_temp(&kw_tmp);
        }
        f(self)?;
        if mutate_args {
            self.emit_store_temp(&args_tmp);
        } else {
            self.emit_store_temp(&kw_tmp);
        }
        self.emit_load_temp(&args_tmp);
        self.emit_load_temp(&kw_tmp);
        Ok(())
    }

    /// `生成位置参数列表与关键字参数字典（栈：args_list`, `kwargs_dict`）。
    fn gen_call_args_and_kwargs(&mut self, args: &[CallArg]) -> Result<()> {
        self.codegen.emit(Instruction::VecNew(0));
        self.codegen.emit(Instruction::DictNew(0));
        for a in args {
            if a.is_kwsplat {
                // kwargs = update(kwargs, dict) — 合并关键字参数字典
                self.gen_expr(&a.value)?;
                self.codegen
                    .emit(Instruction::Load("__merge_kwargs__".into()));
                self.codegen.emit(Instruction::Call { argc: 2 });
            } else if let Some(name) = &a.name {
                // kwargs[name] = value；保留 kwargs 在栈上
                self.with_call_arg_temps(false, |this| {
                    this.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    this.gen_expr(&a.value)?;
                    this.codegen.emit(Instruction::DictSet);
                    Ok(())
                })?;
            } else if a.is_splat {
                self.with_call_arg_temps(true, |this| {
                    this.gen_expr(&a.value)?;
                    this.codegen.emit(Instruction::ListExtend);
                    Ok(())
                })?;
            } else {
                self.with_call_arg_temps(true, |this| {
                    this.gen_expr(&a.value)?;
                    this.codegen.emit(Instruction::ListAppend);
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    fn ensure_local_slot(&mut self, name: &str) -> usize {
        let slots = self.local_slots.get_or_insert_with(HashMap::new);
        if let Some(&slot) = slots.get(name) {
            return slot;
        }
        let slot = self.next_local_slot;
        slots.insert(name.to_string(), slot);
        self.next_local_slot += 1;
        slot
    }

    fn emit_bind_name(&mut self, name: &str) {
        self.emit_bind_name_flags(name, false);
    }

    /// 外层作用域里可作为闭包捕获的词法局部（含已捕获进来的名字）。
    /// 模块级 / 全局绑定不应进 `__make_closure__`，应在内层用 `LoadGlobal` 解析。
    fn is_enclosing_local(&self, name: &str) -> bool {
        // 脚本顶层未逃逸槽不是闭包词法局部：嵌套 func/do 必须走 LoadGlobal。
        self.current_func.is_some()
            && (self
                .local_slots
                .as_ref()
                .is_some_and(|m| m.contains_key(name))
                || self.captured_names.contains(name))
    }

    fn script_fast_slot(&self, name: &str) -> Option<usize> {
        if self.current_func.is_some() {
            return None;
        }
        if self.block_shadows.iter().any(|s| s.contains(name)) {
            return None;
        }
        self.local_slots.as_ref().and_then(|m| m.get(name).copied())
    }

    /// 顶层块内声明、且被嵌套闭包引用的名字必须写成脚本全局：
    /// 块内 `Store` 只写活动绑定，闭包只能通过 `LoadGlobal` 读取。
    fn promote_block_binding(&self, name: &str) -> bool {
        self.current_func.is_none()
            && self.macro_depth == 0
            && self.block_depth > 0
            && self.block_declared.contains(name)
            && self.escaped_block_names.contains(name)
    }

    fn is_fast_local(&self, name: &str) -> bool {
        self.script_fast_slot(name).is_some()
    }

    fn emit_bind_name_flags(&mut self, name: &str, is_const: bool) {
        if self.current_func.is_some() && self.local_slots.is_some() {
            if self.block_depth > 0
                && let Some(set) = self.block_shadows.last_mut()
            {
                set.insert(name.to_string());
            }
            let slot = self.ensure_local_slot(name);
            self.codegen.emit(Instruction::BindFast {
                slot,
                name: name.to_string(),
                is_const,
            });
            return;
        }
        if self.block_depth > 0 {
            // 记录顶层块内声明；供 `promote_block_binding` 判断是否需提升为全局。
            self.block_declared.insert(name.to_string());
        }
        if let Some(slot) = self.script_fast_slot(name) {
            self.codegen.emit(Instruction::StoreFast(slot));
            return;
        }
        self.codegen.emit(Instruction::NewVar {
            name: name.to_string(),
            is_const,
        });
        // 须走 StoreGlobal，写入 module global 表；裸 Store 只写活动 globals，
        // 模块 init 结束后跨模块调用会 NameError（如 `use ….{ C }`）。
        self.emit_store_name(name);
    }

    fn emit_store_temp(&mut self, name: &str) {
        if self.local_slots.is_some() {
            let slot = self.ensure_local_slot(name);
            self.codegen.emit(Instruction::StoreFast(slot));
        } else {
            if self.declared_temps.insert(name.to_string()) {
                self.codegen.emit(Instruction::NewVar {
                    name: name.to_string(),
                    is_const: false,
                });
            }
            self.codegen.emit(Instruction::Store(name.to_string()));
        }
    }

    fn emit_load_temp(&mut self, name: &str) {
        if let Some(slots) = &self.local_slots
            && let Some(&slot) = slots.get(name)
        {
            self.codegen.emit(Instruction::LoadFast(slot));
            return;
        }
        self.codegen.emit(Instruction::Load(name.to_string()));
    }

    fn emit_load_name(&mut self, name: &str) {
        if self.current_func.is_some() {
            if self.block_depth > 0
                && !self
                    .block_shadows
                    .last()
                    .is_some_and(|set| set.contains(name))
                && (self
                    .local_slots
                    .as_ref()
                    .is_some_and(|slots| slots.contains_key(name))
                    || self.captured_names.contains(name))
            {
                // 当前块未声明该名：它属于外层函数帧。按名读取，由 VM 从内
                // 向外查找，而不是误读当前块帧里同号的空槽位。
                self.codegen.emit(Instruction::Load(name.to_string()));
                return;
            }
            let local_binding = self
                .local_slots
                .as_ref()
                .and_then(|slots| slots.get(name).copied());
            if let Some(slot) = local_binding {
                self.codegen.emit(Instruction::LoadFast(slot));
                return;
            }
            if self.captured_names.contains(name) {
                self.codegen.emit(Instruction::Load(name.to_string()));
                return;
            }
            // 已显式绑定（变量 / 导入别名 / 类型声明）的名字优先于内建类型名，
            // 否则 `import std.text as text` 会被内建类型 text 无声覆盖。
            if !self.global_index.contains_key(name)
                && (self.program.struct_defs.contains_key(name)
                    || crate::type_registry::is_registered_primitive(name))
            {
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.to_string())));
                return;
            }
            let slot = self.global_slot(name);
            self.codegen.emit(Instruction::LoadGlobal(slot));
            return;
        }
        if let Some(slot) = self.script_fast_slot(name) {
            self.codegen.emit(Instruction::LoadFast(slot));
            return;
        }
        if !self.global_index.contains_key(name)
            && (self.program.struct_defs.contains_key(name)
                || crate::type_registry::is_registered_primitive(name))
        {
            self.codegen
                .emit(Instruction::Push(Value::type_ref(name.to_string())));
            return;
        }
        if self.macro_depth > 0 || (self.block_depth > 0 && !self.promote_block_binding(name)) {
            self.codegen.emit(Instruction::Load(name.to_string()));
            return;
        }
        let slot = self.global_slot(name);
        self.codegen.emit(Instruction::LoadGlobal(slot));
    }

    fn emit_closure_capture(&mut self, free: &[String]) {
        if free.is_empty() {
            return;
        }
        for name in free {
            self.codegen
                .emit(Instruction::Push(Value::Text(name.clone())));
            self.emit_load_name(name);
        }
        self.codegen.emit(Instruction::DictNew(free.len()));
        self.codegen
            .emit(Instruction::Load("__make_closure__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
    }

    fn emit_text_list(&mut self, names: &[String]) {
        let values: Vec<Value> = names.iter().map(|name| Value::Text(name.clone())).collect();
        self.codegen
            .emit(Instruction::Push(Value::List(Shared::new(values))));
    }

    fn push_loop_context(
        &mut self,
        break_label: usize,
        continue_label: usize,
        label: Option<&str>,
        owns_stack_counter: bool,
        owns_iterator: bool,
    ) {
        self.loop_break_labels.push(break_label);
        self.loop_continue_labels.push(continue_label);
        self.loop_names.push(label.map(str::to_owned));
        self.loop_handler_depths.push(self.handler_stack.len());
        self.loop_owns_stack_counter.push(owns_stack_counter);
        self.loop_owns_iterator.push(owns_iterator);
    }

    fn pop_loop_context(&mut self) {
        self.loop_break_labels.pop();
        self.loop_continue_labels.pop();
        self.loop_names.pop();
        self.loop_handler_depths.pop();
        self.loop_owns_stack_counter.pop();
        self.loop_owns_iterator.pop();
    }

    fn emit_store_name(&mut self, name: &str) {
        if self.current_func.is_some() {
            if self.block_depth > 0
                && !self
                    .block_shadows
                    .last()
                    .is_some_and(|set| set.contains(name))
                && (self
                    .local_slots
                    .as_ref()
                    .is_some_and(|slots| slots.contains_key(name))
                    || self.captured_names.contains(name))
            {
                // 当前块未声明该名：按名写入外层帧（并透过 Cell 回写调用方），
                // 而不是写进当前块帧里同号的空槽位。
                self.codegen.emit(Instruction::Store(name.to_string()));
                return;
            }
            if let Some(slots) = &self.local_slots
                && let Some(&slot) = slots.get(name)
            {
                self.codegen.emit(Instruction::StoreFast(slot));
                return;
            }
            if self.captured_names.contains(name) {
                self.codegen.emit(Instruction::Store(name.to_string()));
                return;
            }
            let slot = self.global_slot(name);
            self.codegen.emit(Instruction::StoreGlobal(slot));
            return;
        }
        if let Some(slot) = self.script_fast_slot(name) {
            self.codegen.emit(Instruction::StoreFast(slot));
            return;
        }
        if (self.macro_depth > 0 || self.block_depth > 0) && !self.promote_block_binding(name) {
            self.codegen.emit(Instruction::Store(name.to_string()));
            return;
        }
        let slot = self.global_slot(name);
        self.codegen.emit(Instruction::StoreGlobal(slot));
    }

    fn expr_is_generic_type_formable(&self, expr: &Expr) -> bool {
        matches!(
            &expr.kind, ExprKind::Var(name) if self
                .program
                .struct_defs
                .get(name.as_str())
                .is_some_and(|def| !def.type_params.is_empty())
        )
    }

    fn gen_type_index_operand(&mut self, expr: &Expr) -> Result<()> {
        match &expr.kind {
            ExprKind::Var(name) => {
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.clone())));
            }
            ExprKind::Index { object, index } => {
                self.gen_type_index_operand(object)?;
                self.gen_type_index_operand(index)?;
                self.codegen.emit(Instruction::Index);
            }
            ExprKind::List(elems) => {
                for e in elems {
                    self.gen_type_index_operand(e)?;
                }
                self.codegen.emit(Instruction::VecNew(elems.len()));
            }
            _ => self.gen_expr(expr)?,
        }
        Ok(())
    }

    pub fn compile(mut self, program: &Program) -> Result<CompiledProgram> {
        let mut program = program.clone();
        let const_macro_names =
            crate::compiler::const_macro::expand_const_macros(&mut program, "<compile>")?;
        let lowered = crate::frontend::function_descriptors::lower_program(&program)?;
        self.const_context = Arc::new(crate::compiler::const_eval::ConstContext::build(&lowered)?);
        let mut out = self.compile_prepared(&lowered)?;
        out.const_macro_names = const_macro_names;
        Ok(out)
    }

    pub fn compile_with_const_values(
        self,
        program: &Program,
        values: HashMap<String, Value>,
    ) -> Result<CompiledProgram> {
        self.compile_with_const_imports(
            program,
            crate::compiler::const_eval::ConstImports {
                values,
                modules: HashMap::new(),
            },
        )
    }

    pub fn compile_with_const_imports(
        mut self,
        program: &Program,
        imports: crate::compiler::const_eval::ConstImports,
    ) -> Result<CompiledProgram> {
        let mut program = program.clone();
        let const_macro_names =
            crate::compiler::const_macro::expand_const_macros(&mut program, "<compile>")?;
        let lowered = crate::frontend::function_descriptors::lower_program_with_imports(
            &program,
            imports.clone(),
        )?;
        self.const_context = Arc::new(
            crate::compiler::const_eval::ConstContext::build_with_imports(&lowered, imports)?,
        );
        let mut out = self.compile_prepared(&lowered)?;
        out.const_macro_names = const_macro_names;
        Ok(out)
    }

    fn compile_prepared(mut self, program: &Program) -> Result<CompiledProgram> {
        self.std_range_aliases.clear();
        for located in &program.stmts {
            match &located.stmt {
                Stmt::Use { module, items } => {
                    let std_math = matches!(
                        module,
                        ModuleRef::Qualified(parts)
                            if parts.len() == 2 && parts[0] == "std" && parts[1] == "math"
                    );
                    for item in items {
                        let bind = item.alias.clone().unwrap_or_else(|| item.name.clone());
                        if std_math && item.name == "range" {
                            self.std_range_aliases.insert(bind);
                        } else {
                            self.std_range_aliases.remove(&bind);
                        }
                    }
                }
                Stmt::Import { path, alias, .. } => {
                    let bind = alias
                        .clone()
                        .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path).to_string());
                    self.std_range_aliases.remove(&bind);
                }
                Stmt::VarDecl { name, .. }
                | Stmt::FuncDecl { name, .. }
                | Stmt::FriendFuncDecl { name, .. }
                | Stmt::StructDecl { name, .. }
                | Stmt::EnumDecl { name, .. }
                | Stmt::VariantDecl { name, .. }
                | Stmt::ProtocolDecl { name, .. }
                | Stmt::MacroDecl { name, .. } => {
                    self.std_range_aliases.remove(name);
                }
                Stmt::DestructDecl { pattern, .. } => {
                    for name in destruct_bound_names(pattern) {
                        self.std_range_aliases.remove(&name);
                    }
                }
                _ => {}
            }
        }
        let mut assigned_names = HashSet::new();
        collect_assigned_names(&program.stmts, &mut assigned_names);
        for name in assigned_names {
            self.std_range_aliases.remove(&name);
        }
        // quote/snippet 用 block_depth 走名字 Load/Store，不要改成脚本快局部。
        let mut unescaped = if self.block_depth == 0 {
            self.escaped_block_names = free_vars::nested_callable_free_names(program);
            free_vars::unescaped_script_var_names(program)
        } else {
            Vec::new()
        };
        if !unescaped.is_empty() {
            // 运行期宏的 token 实参不参与静态自由变量分析，但展开后会直接
            // 读写调用方绑定（如 `run{ flag = 123 }`）。这类名字若被分配
            // 脚本快局部槽，eval 帧写的是脚本全局/捕获副本，调用方槽位读不到
            // 更新；把它们留在脚本全局表，赋值才能与直接模板一致。
            let macro_names = macro_argument_identifiers(program);
            unescaped.retain(|name| !macro_names.contains(name));
        }
        if !unescaped.is_empty() {
            let mut slots = HashMap::new();
            for (i, name) in unescaped.iter().enumerate() {
                slots.insert(name.clone(), i);
            }
            self.next_local_slot = unescaped.len();
            self.local_slots = Some(slots);
        }
        for stmt in &program.stmts {
            self.gen_stmt(stmt, true)?;
        }
        if let Some(err) = self.codegen_error.take() {
            return Err(err);
        }
        let mut flush = Vec::new();
        if self.local_slots.is_some() {
            for name in &unescaped {
                let loc = self
                    .local_slots
                    .as_ref()
                    .and_then(|m| m.get(name).copied())
                    .expect("unescaped name has a fast slot");
                let g = self.global_slot(name);
                flush.push((loc, g));
            }
            self.program.script_frame_slots = self.next_local_slot;
            self.program.script_local_to_global = flush;
        }
        self.codegen.emit(Instruction::Ret);
        self.codegen.patch_labels().map_err(RuntimeError::msg)?;
        crate::specialize::specialize_instructions(&mut self.codegen.code);
        let (compacted, remap) =
            crate::opcode::compact_bytecode(std::mem::take(&mut self.codegen.code));
        let (fused, remap2) = crate::opcode::peephole_fuse(compacted);
        self.codegen.code = fused;
        crate::stack_effect::verify_compiled("script", &self.codegen.code)?;
        self.program.code = std::mem::take(&mut self.codegen.code);
        self.program.hot = crate::hot_code::HotCode::encode(&self.program.code);
        let lm = crate::opcode::compact_parallel(&self.codegen.line_map, &remap);
        self.program.line_map = crate::opcode::compact_parallel(&lm, &remap2);
        let cm = crate::opcode::compact_parallel(&self.codegen.column_map, &remap);
        self.program.column_map = crate::opcode::compact_parallel(&cm, &remap2);
        self.attach_compile_global_envs();
        Ok(self.program)
    }

    /// 将本编译单元的全局名表绑定到各函数，使 `LoadGlobal` 下标
    /// 在 REPL 多次 `load_program` 替换后仍保持有效。
    fn attach_compile_global_envs(&mut self) {
        let env = Arc::new(crate::opcode::ModuleGlobalEnv {
            global_names: self.program.global_names.clone(),
            globals: std::sync::Arc::new(crate::shared::SyncCell::new(HashMap::new())),
            package_id: String::new(),
            package_root: None,
            finalized: false,
        });
        let updated: HashMap<String, Arc<FunctionObject>> = self
            .program
            .functions
            .iter()
            .map(|(k, f)| {
                let func = if f.module_env.is_none() {
                    let mut func = (**f).clone();
                    func.module_env = Some(env.clone());
                    Arc::new(func)
                } else {
                    f.clone()
                };
                (k.clone(), func)
            })
            .collect();
        self.program.functions = updated;
        Self::patch_function_pushes(&mut self.program.code, &self.program.functions, &env);
        // 函数体内嵌套的 `Push(Function)`。
        let names: Vec<String> = self.program.functions.keys().cloned().collect();
        for name in names {
            let Some(f) = self.program.functions.get(&name).cloned() else {
                continue;
            };
            let mut body = (*f.body).clone();
            if !Self::patch_function_pushes(&mut body, &self.program.functions, &env) {
                continue;
            }
            let mut func = (*f).clone();
            func.body = Arc::new(body);
            func.hot = crate::hot_code::HotCode::encode(&func.body);
            self.program.functions.insert(name, Arc::new(func));
        }
    }

    fn patch_function_pushes(
        code: &mut [Instruction],
        functions: &HashMap<String, Arc<FunctionObject>>,
        env: &Arc<crate::opcode::ModuleGlobalEnv>,
    ) -> bool {
        let mut changed = false;
        for ins in code.iter_mut() {
            if let Instruction::Push(Value::Function(f)) = ins {
                if f.module_env.is_some() {
                    continue;
                }
                let replacement = functions.get(&f.name).map_or_else(
                    || {
                        let mut func = (**f).clone();
                        func.module_env = Some(env.clone());
                        Arc::new(func)
                    },
                    |u| {
                        if u.module_env.is_some() {
                            u.clone()
                        } else {
                            let mut func = (**u).clone();
                            func.module_env = Some(env.clone());
                            Arc::new(func)
                        }
                    },
                );
                *ins = Instruction::Push(Value::Function(replacement));
                changed = true;
            }
        }
        changed
    }

    /// 编译运行时展开片段（如 quote 体）。`lexical_bindings` 非空时名字经 `Load`/`Store`
    /// 解析，使运行时提供的 quote `with` 绑定可见。
    pub fn compile_snippet(
        program: &Program,
        lexical_bindings: &[String],
    ) -> Result<CompiledProgram> {
        let mut generator = Self::new();
        if !lexical_bindings.is_empty() {
            generator.block_depth = 1;
        }
        generator.compile(program)
    }

    /// Runtime evaluation shares ordinary function codegen. Returning the
    /// definition tables also preserves declarations inside evaluated blocks.
    pub(crate) fn compile_runtime_block(
        body: &Block,
        captured: HashMap<String, Value>,
        environment: Option<&Arc<crate::opcode::ModuleGlobalEnv>>,
    ) -> Result<(FunctionObject, CompiledProgram)> {
        let mut generator = Self::new();
        if let Some(env) = environment {
            for (slot, name) in env.global_names.iter().enumerate() {
                if !name.is_empty() {
                    generator.global_index.insert(name.clone(), slot);
                }
            }
            generator.next_global_sym = env.global_names.len();
        }
        let mut func = generator.compile_function(
            "<eval>",
            &[],
            body,
            CompileFnExtras {
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                captured_names: captured.keys().cloned().collect(),
                is_generator: false,
                display_name: None,
            },
        )?;
        if !captured.is_empty() {
            // 捕获走 locals_stack 装载，禁用轻量（栈槽）执行路径。
            func.flags.set(crate::opcode::FuncFlags::LIGHTWEIGHT, false);
            func.captured = Some(captured);
        }
        if let (Some(compiled), Some(original)) = (&mut func.module_env, environment) {
            let env = Arc::make_mut(compiled);
            env.globals = original.globals.clone();
            env.package_id.clone_from(&original.package_id);
            env.finalized = original.finalized;
        }
        func.refresh_hot_call_argc();
        Ok((func, generator.program))
    }

    /// Give a native body the same return-expression semantics and lexical
    /// environment as an ordinary function. Compile once when binding it;
    /// never interpret a second, reduced expression language at call time.
    pub(crate) fn compile_native_return_wrapper(
        original: &FunctionObject,
        native: Value,
    ) -> Result<FunctionObject> {
        let mut generator = Self::new();
        if let Some(env) = &original.module_env {
            for (slot, name) in env.global_names.iter().enumerate() {
                if !name.is_empty() {
                    generator.global_index.insert(name.clone(), slot);
                }
            }
            generator.next_global_sym = env.global_names.len();
            generator.program.global_names.clone_from(&env.global_names);
        }
        // NUL cannot occur in a source identifier, so this capture cannot
        // shadow a name used by the user's return expression.
        let native_name = "\0native_body";
        let mut captured = original.captured.clone().unwrap_or_default();
        captured.insert(native_name.into(), native);
        let loc = original
            .return_wrapper
            .as_ref()
            .map_or(SourceLoc::default(), |expr| expr.loc);
        let call = Expr::new(
            loc,
            ExprKind::Call {
                callee: Box::new(Expr::new(loc, ExprKind::Var(native_name.into()))),
                args: original
                    .params
                    .iter()
                    .map(|param| CallArg {
                        name: None,
                        is_splat: false,
                        is_kwsplat: false,
                        value: Expr::new(loc, ExprKind::Var(param.name.clone())),
                    })
                    .collect(),
            },
        );
        let body = vec![LocatedStmt {
            line: loc.line,
            column: loc.column,
            stmt: Stmt::Return(Some(call)),
        }];
        let mut func = generator.compile_function(
            &original.name,
            &original.params,
            &body,
            CompileFnExtras {
                return_type: original.return_type.as_ref(),
                return_strong: original.return_strong(),
                return_wrapper: original.return_wrapper.clone(),
                captured_names: captured.keys().cloned().collect(),
                is_generator: false,
                display_name: original.display_name.clone(),
            },
        )?;
        func.captured = Some(captured);
        func.defaults = original.defaults.clone();
        func.param_types = original.param_types.clone();
        func.return_type_value = original.return_type_value.clone();
        func.flags.set(
            crate::opcode::FuncFlags::TYPES_RESOLVED,
            original.types_resolved(),
        );
        func.module_env = original.module_env.clone();
        func.source = original.source.clone();
        func.source_file = original.source_file.clone();
        func.refresh_hot_call_argc();
        Ok(func)
    }

    fn push_type_scope(&mut self) {
        self.type_env.push(HashMap::new());
    }

    fn pop_type_scope(&mut self) {
        if self.type_env.len() > 1 {
            self.type_env.pop();
        }
    }

    fn bind_type(&mut self, name: &str, ty: Expr, strict: bool) {
        if let Some(scope) = self.type_env.last_mut() {
            scope.insert(name.to_string(), (ty, strict));
        }
    }

    fn lookup_strict_type(&self, name: &str) -> Option<&Expr> {
        for scope in self.type_env.iter().rev() {
            if let Some((ty, strict)) = scope.get(name) {
                if *strict {
                    return Some(ty);
                }
                return None;
            }
        }
        None
    }

    fn emit_type_check(&mut self, ty: &Expr) -> Result<()> {
        self.gen_expr(ty)?;
        self.codegen.emit(Instruction::TypeCheck);
        Ok(())
    }

    const fn field_strict(typed: bool, type_strong: bool, type_expr: Option<&Expr>) -> bool {
        type_expr.is_some() && (type_strong || typed)
    }

    fn maybe_register_export(&mut self, visibility: Visibility, name: &str, top_level: bool) {
        // 默认私有：只有显式 `export` 的顶层声明才注册为模块导出。
        if top_level && visibility == Visibility::Exported {
            self.codegen
                .emit(Instruction::RegisterExport(name.to_string()));
        }
    }
}

fn value_contains_frozen(value: &Value) -> bool {
    match value {
        Value::Frozen(_) => true,
        Value::Tuple(items) => items.iter().any(value_contains_frozen),
        _ => false,
    }
}

impl Default for Generator {
    fn default() -> Self {
        Self::new()
    }
}

/// 收集程序所有运行期宏调用 token 中的标识符名。
fn macro_argument_identifiers(program: &Program) -> HashSet<String> {
    struct Collect<'a>(&'a mut HashSet<String>);
    impl crate::frontend::visit::VisitMut for Collect<'_> {
        fn expr(&mut self, expr: &mut Expr) {
            if let ExprKind::MacroCall { tokens, .. } = &expr.kind {
                for token in tokens {
                    if matches!(token.kind, crate::frontend::token::TokenKind::Identifier) {
                        self.0.insert(token.value.clone());
                    }
                }
            }
            crate::frontend::visit::walk_expr(self, expr);
        }
    }
    let mut scan = program.clone();
    let mut names = HashSet::new();
    let mut collector = Collect(&mut names);
    crate::frontend::visit::block(&mut collector, &mut scan.stmts);
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_global_slot_is_compile_error() {
        let mut generator = Generator::new();
        assert_eq!(generator.global_slot("first"), 0);
        generator.ensure_global_name_at(0, "second");

        let Err(err) = generator.compile(&Program { stmts: Vec::new() }) else {
            panic!("slot conflict must be propagated");
        };
        assert!(err.message().contains("claimed by both"));
    }

    #[test]
    fn specialize_generic_template_reports_slot_conflict() {
        let mut generator = Generator::new();
        assert_eq!(generator.global_slot("first"), 0);
        generator.ensure_global_name_at(0, "second");

        let template = GenericFunctionTemplate {
            name: "id".into(),
            display_name: None,
            type_params: Vec::new(),
            params: Vec::new(),
            body: Vec::new(),
            return_type: None,
            return_strong: false,
            return_wrapper: None,
            is_generator: false,
            source: None,
            source_file: "<test>".into(),
        };
        let ctx = TypeCheckContext {
            struct_defs: HashMap::new(),
            functions: HashMap::new(),
            protocols: HashMap::new(),
        };
        let mut cache = HashMap::new();
        let Err(err) = Generator::specialize_generic_template_in(
            generator,
            &template,
            &ctx,
            &mut cache,
            "id".into(),
            Vec::new(),
            Vec::new(),
            None,
            None,
        ) else {
            panic!("slot conflict must be propagated from specialize_generic_template");
        };
        assert!(err.message().contains("claimed by both"));
    }
}
