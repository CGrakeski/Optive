use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::ast::{
    BinaryOp, Block, CallArg, CatchClause, CatchPattern, DelTarget, DestructElem, DestructPattern,
    EnumMemberDecl, EnumMethodDecl, Expr, ExprKind, FStringPart, ForItem, FuncParam, LValue,
    LocatedStmt, MacroCallArg, MacroParam, MatchCase, ModuleRef, Pattern, PatternElem, Program,
    SelectCase, SourceLoc, Stmt, UnaryOp, VariantCaseDecl, Visibility, RET_WRAPPER_VAL,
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
use crate::Result;

use crate::shared::Shared;

mod helpers;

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
        if let Some(slots) = &self.local_slots {
            if let Some(&slot) = slots.get(name) {
                self.codegen.emit(Instruction::LoadFast(slot));
                return;
            }
        }
        self.codegen.emit(Instruction::Load(name.to_string()));
    }

    fn emit_load_name(&mut self, name: &str) {
        if self.current_func.is_some() {
            let local_binding = self
                .local_slots
                .as_ref()
                .and_then(|slots| slots.get(name).copied());
            if local_binding.is_none()
                && (self.program.struct_defs.contains_key(name)
                    || crate::type_registry::is_registered_primitive(name))
            {
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.to_string())));
                return;
            }
            if let Some(slot) = local_binding {
                self.codegen.emit(Instruction::LoadFast(slot));
                return;
            }
            if self.captured_names.contains(name) {
                self.codegen.emit(Instruction::Load(name.to_string()));
                return;
            }
            let slot = self.global_slot(name);
            self.codegen.emit(Instruction::LoadGlobal(slot));
            return;
        }
        if self.script_fast_slot(name).is_none()
            && (self.program.struct_defs.contains_key(name)
                || crate::type_registry::is_registered_primitive(name))
        {
            self.codegen
                .emit(Instruction::Push(Value::type_ref(name.to_string())));
            return;
        }
        if let Some(slot) = self.script_fast_slot(name) {
            self.codegen.emit(Instruction::LoadFast(slot));
            return;
        }
        if self.macro_depth > 0 || (self.block_depth > 0 && !self.promote_block_binding(name)) {
            self.codegen.emit(Instruction::Load(name.to_string()));
            return;
        }
        let slot = self.global_slot(name);
        self.codegen.emit(Instruction::LoadGlobal(slot));
    }

    fn emit_store_name(&mut self, name: &str) {
        if self.current_func.is_some() {
            if let Some(slots) = &self.local_slots {
                if let Some(&slot) = slots.get(name) {
                    self.codegen.emit(Instruction::StoreFast(slot));
                    return;
                }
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
        let lowered = crate::frontend::function_descriptors::lower_program(program)?;
        self.const_context = Arc::new(crate::compiler::const_eval::ConstContext::build(&lowered)?);
        self.compile_prepared(&lowered)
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
        let lowered = crate::frontend::function_descriptors::lower_program_with_imports(
            program,
            imports.clone(),
        )?;
        self.const_context = Arc::new(
            crate::compiler::const_eval::ConstContext::build_with_imports(&lowered, imports)?,
        );
        self.compile_prepared(&lowered)
    }

    fn compile_prepared(mut self, program: &Program) -> Result<CompiledProgram> {
        // quote/snippet 用 block_depth 走名字 Load/Store，不要改成脚本快局部。
        let unescaped = if self.block_depth == 0 {
            self.escaped_block_names = free_vars::nested_callable_free_names(program);
            free_vars::unescaped_script_var_names(program)
        } else {
            Vec::new()
        };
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
        let mut gen = Self::new();
        if !lexical_bindings.is_empty() {
            gen.block_depth = 1;
        }
        gen.compile(program)
    }

    /// Runtime evaluation shares ordinary function codegen. Returning the
    /// definition tables also preserves declarations inside evaluated blocks.
    pub(crate) fn compile_runtime_block(
        body: &Block,
        captured: HashMap<String, Value>,
        environment: Option<&Arc<crate::opcode::ModuleGlobalEnv>>,
    ) -> Result<(FunctionObject, CompiledProgram)> {
        let mut gen = Self::new();
        if let Some(env) = environment {
            for (slot, name) in env.global_names.iter().enumerate() {
                if !name.is_empty() {
                    gen.global_index.insert(name.clone(), slot);
                }
            }
            gen.next_global_sym = env.global_names.len();
        }
        let mut func = gen.compile_function(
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
            func.captured = Some(captured);
        }
        if let (Some(compiled), Some(original)) = (&mut func.module_env, environment) {
            let env = Arc::make_mut(compiled);
            env.globals = original.globals.clone();
            env.package_id.clone_from(&original.package_id);
            env.finalized = original.finalized;
        }
        func.refresh_hot_call_argc();
        Ok((func, gen.program))
    }

    /// Give a native body the same return-expression semantics and lexical
    /// environment as an ordinary function. Compile once when binding it;
    /// never interpret a second, reduced expression language at call time.
    pub(crate) fn compile_native_return_wrapper(
        original: &FunctionObject,
        native: Value,
    ) -> Result<FunctionObject> {
        let mut gen = Self::new();
        if let Some(env) = &original.module_env {
            for (slot, name) in env.global_names.iter().enumerate() {
                if !name.is_empty() {
                    gen.global_index.insert(name.clone(), slot);
                }
            }
            gen.next_global_sym = env.global_names.len();
            gen.program.global_names.clone_from(&env.global_names);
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
        let mut func = gen.compile_function(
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
        // 历史语义：无修饰符与 `export` 均注册为导出；仅 `intern` 不导出。
        if top_level && visibility != Visibility::Internal {
            self.codegen
                .emit(Instruction::RegisterExport(name.to_string()));
        }
    }

    fn gen_stmt(&mut self, located: &LocatedStmt, top_level: bool) -> Result<()> {
        self.codegen.set_loc(located.line, located.column);
        let stmt = &located.stmt;
        match stmt {
            Stmt::VarDecl {
                name,
                is_const,
                is_var,
                init,
                type_expr,
                type_strong,
                visibility,
                ..
            } => {
                let immutable = *is_const || !*is_var;
                if self.current_func.is_some() && self.local_slots.is_some() {
                    let slot = self.ensure_local_slot(name);
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong {
                            if let Some(ty) = type_expr {
                                self.emit_type_check(ty)?;
                            }
                        }
                    } else {
                        self.codegen.emit(Instruction::Push(Value::None));
                    }
                    self.codegen.emit(Instruction::BindFast {
                        slot,
                        name: name.clone(),
                        is_const: immutable,
                    });
                } else if self.current_func.is_none() && self.block_depth > 0 {
                    if let Some(set) = self.block_shadows.last_mut() {
                        set.insert(name.clone());
                    }
                    self.block_declared.insert(name.clone());
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: immutable,
                    });
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong {
                            if let Some(ty) = type_expr {
                                self.emit_type_check(ty)?;
                            }
                        }
                        self.emit_store_name(name);
                    }
                } else if self.is_fast_local(name) {
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong {
                            if let Some(ty) = type_expr {
                                self.emit_type_check(ty)?;
                            }
                        }
                    } else {
                        self.codegen.emit(Instruction::Push(Value::None));
                    }
                    let slot = self.ensure_local_slot(name);
                    self.codegen.emit(Instruction::StoreFast(slot));
                    if immutable {
                        // Script fast locals need their first store before the
                        // binding becomes immutable. `NewVar` seals subsequent
                        // stores without changing the already initialized slot.
                        self.codegen.emit(Instruction::NewVar {
                            name: name.clone(),
                            is_const: true,
                        });
                    }
                } else {
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: immutable,
                    });
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong {
                            if let Some(ty) = type_expr {
                                self.emit_type_check(ty)?;
                            }
                        }
                        self.emit_store_name(name);
                    }
                }
                if let Some(ty) = type_expr {
                    if *type_strong {
                        self.bind_type(name, ty.clone(), true);
                    }
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::DestructDecl {
                pattern,
                init,
                is_const,
                is_var,
                visibility,
                ..
            } => {
                self.gen_expr(init)?;
                self.gen_destruct_bind(pattern, *is_const || !*is_var, true)?;
                if top_level {
                    for name in destruct_bound_names(pattern) {
                        self.maybe_register_export(*visibility, &name, true);
                    }
                }
            }
            Stmt::DestructAssign { pattern, value } => {
                self.gen_expr(value)?;
                self.gen_destruct_bind(pattern, false, false)?;
            }
            Stmt::Assign { target, value } => match target {
                LValue::Member { object, field } => {
                    self.gen_expr(object)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::SetField(field.clone()));
                }
                LValue::Index { object, index } => {
                    self.gen_expr(object)?;
                    self.gen_expr(index)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::IndexSet);
                }
                LValue::Slice {
                    object,
                    start,
                    end,
                    step,
                } => {
                    self.gen_expr(object)?;
                    self.gen_slice_bound(start.as_deref())?;
                    self.gen_slice_bound(end.as_deref())?;
                    self.gen_slice_bound(step.as_deref())?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::SliceSet);
                }
                LValue::Name(name) => {
                    self.gen_expr(value)?;
                    if let Some(ty) = self.lookup_strict_type(name).cloned() {
                        self.emit_type_check(&ty)?;
                    }
                    self.emit_store_name(name);
                }
            },
            Stmt::FuncDecl {
                name,
                type_params,
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
                visibility,
                decorators,
                is_generator,
                is_const,
                descriptors,
            } => {
                if *is_const {
                    return Ok(());
                }
                let is_gen = *is_generator;
                let display_name = self.function_display_name(descriptors)?;
                if type_params.is_empty() {
                    let free = if self.local_slots.is_some() {
                        free_vars::free_vars_with_return_wrapper(
                            params,
                            body,
                            return_wrapper.as_ref(),
                        )
                        .into_iter()
                        .filter(|n| self.is_enclosing_local(n))
                        .collect()
                    } else {
                        Vec::new()
                    };
                    let captured: HashSet<String> = free.iter().cloned().collect();
                    let func = self.compile_function(
                        name,
                        params,
                        body,
                        CompileFnExtras {
                            return_type: return_type.as_ref(),
                            return_strong: *return_strong,
                            return_wrapper: return_wrapper.clone(),
                            captured_names: captured,
                            is_generator: is_gen,
                            display_name: display_name.clone(),
                        },
                    )?;
                    self.program
                        .functions
                        .insert(name.clone(), Arc::new(func.clone()));
                    self.emit_function_value_with_defaults(params, func)?;
                    if !free.is_empty() {
                        for fname in &free {
                            self.codegen
                                .emit(Instruction::Push(Value::Text(fname.clone())));
                            self.emit_load_name(fname);
                        }
                        self.codegen.emit(Instruction::DictNew(free.len()));
                        self.codegen
                            .emit(Instruction::Load("__make_closure__".into()));
                        self.codegen.emit(Instruction::Call { argc: 2 });
                    }
                } else {
                    let template = Arc::new(GenericFunctionTemplate {
                        name: name.clone(),
                        display_name,
                        type_params: type_params.clone(),
                        params: params.clone(),
                        body: body.clone(),
                        return_type: return_type.clone(),
                        return_strong: *return_strong,
                        return_wrapper: return_wrapper.clone(),
                        is_generator: is_gen,
                        source: None,
                        source_file: "<script>".into(),
                    });
                    self.program
                        .generic_functions
                        .insert(name.clone(), template.clone());
                    self.codegen
                        .emit(Instruction::Push(Value::GenericFunction(template)));
                }
                self.gen_apply_decorators(decorators)?;
                if self.is_fast_local(name) {
                    let slot = self.ensure_local_slot(name);
                    self.codegen.emit(Instruction::StoreFast(slot));
                } else {
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: false,
                    });
                    self.emit_store_name(name);
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::ProtocolDecl {
                name,
                members,
                visibility,
            } => {
                let def = Arc::new(protocol::protocol_from_members(
                    name.clone(),
                    members.clone(),
                ));
                self.program.protocols.insert(name.clone(), def);
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.clone())));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: true,
                });
                self.emit_store_name(name);
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::MacroDecl {
                name,
                params,
                body,
                visibility,
            } => {
                let mac = self.compile_macro(name, params, body)?;
                self.program
                    .macros
                    .insert(name.clone(), Arc::new(mac.clone()));
                self.codegen
                    .emit(Instruction::Push(Value::Macro(Arc::new(mac))));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: false,
                });
                self.codegen.emit(Instruction::Store(name.clone()));
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::FriendFuncDecl {
                name,
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
                visibility,
            } => {
                if let (Some(params), Some(body)) = (params, body) {
                    let handler = self.compile_function(
                        &format!("{name}.__dispatch__"),
                        params,
                        body,
                        CompileFnExtras {
                            return_type: return_type.as_ref(),
                            return_strong: *return_strong,
                            return_wrapper: return_wrapper.clone(),
                            captured_names: HashSet::new(),
                            is_generator: false,
                            display_name: None,
                        },
                    )?;
                    self.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    self.codegen
                        .emit(Instruction::Push(Value::Function(Arc::new(handler))));
                    self.codegen.emit(Instruction::ResolveFuncTypes);
                    self.codegen
                        .emit(Instruction::Load("__register_dispatch_handler__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                } else {
                    self.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    self.codegen
                        .emit(Instruction::Load("__ensure_dispatch__".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::Return(expr) => {
                if self.yielding {
                    // 8B：`return expr` ≡ 再 yield 一次后结束；裸 return 直接结束。
                    if let Some(e) = expr {
                        self.gen_expr(e)?;
                        self.codegen.emit(Instruction::Yield);
                    }
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.gen_return_from_tos()?;
                } else {
                    self.gen_return_expr(expr.as_ref())?;
                }
            }
            Stmt::Yield(expr) => {
                if !self.yielding {
                    return Err(RuntimeError::msg(
                        "`yield` is only valid inside a generator function or do",
                    ));
                }
                if let Some(e) = expr {
                    self.gen_expr(e)?;
                } else {
                    self.codegen.emit(Instruction::Push(Value::None));
                }
                self.codegen.emit(Instruction::Yield);
            }
            Stmt::YieldFrom(expr) => {
                if !self.yielding {
                    return Err(RuntimeError::msg(
                        "`yield from` is only valid inside a generator function or do",
                    ));
                }
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::YieldFrom);
            }
            Stmt::Expr(e) => {
                self.gen_expr(e)?;
                if top_level {
                    // 顶层保留栈顶值供 REPL / 最后结果
                } else {
                    self.codegen.emit(Instruction::Pop);
                }
            }
            Stmt::If {
                cond,
                then_block,
                elifs,
                else_block,
            } => {
                self.gen_if(cond, then_block, elifs, else_block.as_ref(), top_level)?;
            }
            Stmt::While { label, cond, body } => {
                let start = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                self.codegen.mark_label(start);
                self.gen_expr(cond)?;
                let jmp = self.codegen.emit(Instruction::GotoIfNot(end));
                self.loop_break_labels.push(end);
                self.loop_continue_labels.push(start);
                self.loop_names.push(label.clone());
                self.loop_handler_depths.push(self.handler_stack.len());
                self.loop_owns_stack_counter.push(false);
                self.loop_owns_iterator.push(false);
                self.gen_block(body, false)?;
                self.loop_break_labels.pop();
                self.loop_continue_labels.pop();
                self.loop_names.pop();
                self.loop_handler_depths.pop();
                self.loop_owns_stack_counter.pop();
                self.loop_owns_iterator.pop();
                self.codegen.emit(Instruction::Goto(start));
                self.codegen.mark_label(end);
                let _ = jmp;
            }
            Stmt::Loop { label, count, body } => {
                let start = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                let owns_counter = count.is_some();
                if let Some(c) = count {
                    self.gen_expr(c)?;
                }
                self.codegen.mark_label(start);
                if owns_counter {
                    let done = self.codegen.fresh_label();
                    self.codegen.emit(Instruction::LoopCountdown(done));
                    self.loop_break_labels.push(end);
                    self.loop_continue_labels.push(start);
                    self.loop_names.push(label.clone());
                    self.loop_handler_depths.push(self.handler_stack.len());
                    self.loop_owns_stack_counter.push(true);
                    self.loop_owns_iterator.push(false);
                    self.gen_block(body, false)?;
                    self.loop_break_labels.pop();
                    self.loop_continue_labels.pop();
                    self.loop_names.pop();
                    self.loop_handler_depths.pop();
                    self.loop_owns_stack_counter.pop();
                    self.loop_owns_iterator.pop();
                    self.codegen.emit(Instruction::Goto(start));
                    self.codegen.mark_label(done);
                    // break 跳向 `end`；与 `done` 同 PC，否则 patch_labels 报 undefined label。
                    self.codegen.mark_label(end);
                } else {
                    self.loop_break_labels.push(end);
                    self.loop_continue_labels.push(start);
                    self.loop_names.push(label.clone());
                    self.loop_handler_depths.push(self.handler_stack.len());
                    self.loop_owns_stack_counter.push(false);
                    self.loop_owns_iterator.push(false);
                    self.gen_block(body, false)?;
                    self.loop_break_labels.pop();
                    self.loop_continue_labels.pop();
                    self.loop_names.pop();
                    self.loop_handler_depths.pop();
                    self.loop_owns_stack_counter.pop();
                    self.loop_owns_iterator.pop();
                    self.codegen.emit(Instruction::Goto(start));
                    self.codegen.mark_label(end);
                }
            }
            Stmt::For {
                label,
                items,
                body,
                else_block,
            } => {
                self.gen_for(label.as_deref(), items, body, else_block.as_ref())?;
            }
            Stmt::Break(label) => {
                let index = self.loop_index(label.as_deref(), "break")?;
                let lbl = self.loop_break_labels[index];
                let depth = self.loop_handler_depths[index];
                self.emit_handler_exit_cleanups(depth);
                // Discard inner loop frames from innermost to outermost. The target
                // `for` frame is retained because its end label performs IterEnd.
                for nested in (index + 1..self.loop_names.len()).rev() {
                    if self.loop_owns_stack_counter[nested] {
                        self.codegen.emit(Instruction::Pop);
                    } else if self.loop_owns_iterator[nested] {
                        self.codegen.emit(Instruction::IterEnd);
                    }
                }
                if self.loop_owns_stack_counter[index] {
                    self.codegen.emit(Instruction::Pop);
                }
                self.codegen.emit(Instruction::Goto(lbl));
            }
            Stmt::Continue(label) => {
                let index = self.loop_index(label.as_deref(), "continue")?;
                let lbl = self.loop_continue_labels[index];
                let depth = self.loop_handler_depths[index];
                self.emit_handler_exit_cleanups(depth);
                // Preserve the target loop's own counter, discard nested ones.
                for nested in (index + 1..self.loop_names.len()).rev() {
                    if self.loop_owns_stack_counter[nested] {
                        self.codegen.emit(Instruction::Pop);
                    } else if self.loop_owns_iterator[nested] {
                        self.codegen.emit(Instruction::IterEnd);
                    }
                }
                self.codegen.emit(Instruction::Goto(lbl));
            }
            Stmt::Defer(_) => {
                return Err(RuntimeError::msg(
                    "internal: defer must be compiled as part of its enclosing block",
                ));
            }
            Stmt::Block(stmts) => {
                self.codegen.emit(Instruction::EnterScope);
                self.block_depth += 1;
                self.block_shadows.push(HashSet::new());
                self.gen_block(stmts, top_level)?;
                self.block_shadows.pop();
                self.block_depth -= 1;
                self.codegen.emit(Instruction::LeaveScope);
            }
            Stmt::StructDecl {
                visibility,
                typed,
                name,
                type_params,
                base,
                fields,
                methods,
                layout,
                ..
            } => {
                let own_field_names: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
                let own_mutable: Vec<bool> = fields.iter().map(|f| f.mutable).collect();
                let own_field_types: Vec<FieldTypeInfo> = fields
                    .iter()
                    .map(|f| FieldTypeInfo {
                        type_expr: f.type_expr.clone(),
                        strict: Self::field_strict(*typed, f.type_strong, f.type_expr.as_ref()),
                    })
                    .collect();
                // 继承：把基类字段并入前面。子类同名字段覆盖元数据，但保留基类
                // 首次出现的位置；这样构造参数顺序与 `let`/`var` 声明顺序一致。
                let mut field_names = own_field_names.clone();
                let mut mutable = own_mutable.clone();
                let mut field_types = own_field_types.clone();
                let mut base_field_defaults: Vec<Option<Arc<FunctionObject>>> = Vec::new();
                if let Some(base_name) = base {
                    let inherited = self.program.struct_defs.get(base_name).map(|d| {
                        (
                            d.fields.clone(),
                            d.mutable_fields.clone(),
                            d.field_types.clone(),
                            d.field_defaults.clone(),
                        )
                    });
                    if let Some((base_fields, base_mutable, base_types, base_defaults)) = inherited
                    {
                        let mut merged_names: Vec<String> = Vec::new();
                        let mut merged_mutable: Vec<bool> = Vec::new();
                        let mut merged_types: Vec<FieldTypeInfo> = Vec::new();
                        let mut merged_defaults: Vec<Option<Arc<FunctionObject>>> = Vec::new();
                        for (i, n) in base_fields.iter().enumerate() {
                            merged_names.push(n.clone());
                            merged_mutable.push(base_mutable.get(i).copied().unwrap_or(false));
                            merged_types.push(base_types.get(i).cloned().unwrap_or(
                                FieldTypeInfo {
                                    type_expr: None,
                                    strict: false,
                                },
                            ));
                            merged_defaults.push(base_defaults.get(i).cloned().flatten());
                        }
                        for i in 0..own_field_names.len() {
                            let n = &own_field_names[i];
                            if let Some(pos) = merged_names.iter().position(|x| x == n) {
                                merged_mutable[pos] = own_mutable[i];
                                merged_types[pos] = own_field_types[i].clone();
                            } else {
                                merged_names.push(n.clone());
                                merged_mutable.push(own_mutable[i]);
                                merged_types.push(own_field_types[i].clone());
                                merged_defaults.push(None);
                            }
                        }
                        field_names = merged_names;
                        mutable = merged_mutable;
                        field_types = merged_types;
                        base_field_defaults = merged_defaults;
                    }
                }
                let native_layout = if let Some(layout_ty) = layout {
                    let Some(layout_obj) = crate::ffi_extra::resolve_layout_from_expr(layout_ty)
                    else {
                        let hint = crate::types::static_type_value_from_expr(layout_ty)
                            .map(|v| crate::types::type_value_display(&v))
                            .unwrap_or_else(|| format!("{layout_ty:?}"));
                        return Err(RuntimeError::type_err(format!(
                            "struct '{name}': unknown or unsupported layout annotation `{hint}`"
                        )));
                    };
                    if !*typed {
                        return Err(RuntimeError::type_err(format!(
                            "struct '{name}': layout annotation requires `typed struct`"
                        )));
                    }
                    let tmp = StructDef {
                        display_name: crate::value::struct_display_name(name),
                        name: name.clone(),
                        base: base.clone(),
                        fields: field_names.clone(),
                        mutable_fields: mutable.clone(),
                        typed: *typed,
                        field_types: field_types.clone(),
                        field_defaults: Vec::new(),
                        type_params: type_params.clone(),
                        native_layout: None,
                        methods: HashMap::new(),
                        overloads: HashMap::new(),
                    };
                    let computed = crate::ffi_extra::apply_layout(&layout_obj, &tmp)?;
                    Some(Arc::new(computed))
                } else {
                    None
                };
                let def = Arc::new(StructDef {
                    display_name: crate::value::struct_display_name(name),
                    name: name.clone(),
                    base: base.clone(),
                    fields: field_names.clone(),
                    mutable_fields: mutable,
                    typed: *typed,
                    field_types,
                    field_defaults: Vec::new(),
                    type_params: type_params.clone(),
                    native_layout,
                    methods: HashMap::new(),
                    overloads: HashMap::new(),
                });
                self.program.struct_defs.insert(name.clone(), def);
                // 先继承基类默认值，再编译子类自身的默认表达式并按字段位置覆盖。
                let mut field_defaults: Vec<Option<Arc<FunctionObject>>> =
                    std::mem::take(&mut base_field_defaults);
                if field_defaults.len() < field_names.len() {
                    field_defaults.resize(field_names.len(), None);
                }
                for field in fields {
                    let initializer = if let Some(expr) = &field.default_expr {
                        let body = vec![LocatedStmt {
                            line: expr.loc.line,
                            column: expr.loc.column,
                            stmt: Stmt::Return(Some(expr.clone())),
                        }];
                        let params = vec![FuncParam {
                            name: "self".into(),
                            pattern: None,
                            is_variadic: false,
                            is_kwvariadic: false,
                            implicit: false,
                            type_expr: None,
                            type_strong: false,
                            default_expr: None,
                        }];
                        Some(Arc::new(self.compile_function(
                            &format!("{name}.<default:{}>", field.name),
                            &params,
                            &body,
                            CompileFnExtras {
                                return_type: None,
                                return_strong: false,
                                return_wrapper: None,
                                captured_names: HashSet::new(),
                                is_generator: false,
                                display_name: None,
                            },
                        )?))
                    } else {
                        None
                    };
                    if let Some(pos) = field_names.iter().position(|n| n == &field.name) {
                        field_defaults[pos] = initializer;
                    } else {
                        field_defaults.push(initializer);
                    }
                }
                let mut def_methods: HashMap<String, Arc<FunctionObject>> = HashMap::new();
                let mut def_overloads: HashMap<String, Vec<Arc<FunctionObject>>> = HashMap::new();
                for m in methods {
                    let full_name = if m.outside {
                        m.name.clone()
                    } else {
                        format!("{name}.{}", m.name)
                    };
                    let mut params = m.params.clone();
                    if !m.outside && params.first().is_none_or(|p| p.name != "self") {
                        params.insert(
                            0,
                            FuncParam {
                                name: "self".into(),
                                pattern: None,
                                is_variadic: false,
                                is_kwvariadic: false,
                                implicit: false,
                                type_expr: None,
                                type_strong: false,
                                default_expr: None,
                            },
                        );
                    }
                    let return_strong = m.return_strong;
                    let func = self.compile_function(
                        &full_name,
                        &params,
                        &m.body,
                        CompileFnExtras {
                            return_type: m.return_type.as_ref(),
                            return_strong,
                            return_wrapper: m.return_wrapper.clone(),
                            captured_names: HashSet::new(),
                            is_generator: false,
                            display_name: None,
                        },
                    )?;
                    let func_rc = Arc::new(func);
                    if m.outside {
                        self.program.functions.insert(full_name, func_rc.clone());
                        def_methods.insert(m.name.clone(), func_rc);
                    } else if m.overload {
                        def_overloads
                            .entry(m.name.clone())
                            .or_default()
                            .push(func_rc);
                    } else {
                        def_methods.insert(m.name.clone(), func_rc);
                    }
                }
                if !def_methods.contains_key("__unpack__")
                    && !def_overloads.contains_key("__unpack__")
                {
                    let default_unpack = FunctionObject::new(
                        format!("{name}.__unpack__"),
                        vec![FuncParam {
                            name: "self".into(),
                            pattern: None,
                            is_variadic: false,
                            is_kwvariadic: false,
                            implicit: false,
                            type_expr: None,
                            type_strong: false,
                            default_expr: None,
                        }],
                        vec![
                            Instruction::Load("self".into()),
                            Instruction::Load("__struct_unpack__".into()),
                            Instruction::Call { argc: 1 },
                            Instruction::Ret,
                        ],
                    );
                    def_methods.insert("__unpack__".into(), Arc::new(default_unpack));
                }
                // 方法挂到类型对象；`a.b` 经 getattr 查 StructDef.methods。
                let def = self
                    .program
                    .struct_defs
                    .get_mut(name)
                    .expect("struct def inserted above");
                let def = Arc::make_mut(def);
                def.methods = def_methods;
                def.overloads = def_overloads;
                def.field_defaults = field_defaults;
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.clone())));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: false,
                });
                self.emit_store_name(name);
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::EnumDecl {
                name,
                members,
                methods,
                visibility,
            } => {
                self.gen_enum_decl(name, members, methods, *visibility, top_level)?;
            }
            Stmt::VariantDecl {
                name,
                type_params,
                cases,
                visibility,
            } => {
                self.gen_variant_decl(name, type_params, cases, *visibility, top_level);
            }
            Stmt::Import {
                path,
                path_is_string,
                alias,
            } => {
                if *path_is_string {
                    let bind = alias.clone().unwrap_or_else(|| {
                        std::path::Path::new(path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("module")
                            .to_string()
                    });
                    self.codegen.emit(Instruction::FindModFile(path.clone()));
                    self.emit_bind_name(&bind);
                } else {
                    let parts: Vec<String> = path.split('.').map(str::to_string).collect();
                    let bind = alias
                        .clone()
                        .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                    self.codegen.emit(Instruction::FindMod(parts));
                    self.emit_bind_name(&bind);
                }
            }
            Stmt::Use { module, items } => {
                let temp = self.codegen.fresh_temp("__use_mod");
                self.emit_load_module_ref(module);
                self.emit_store_temp(&temp);
                for item in items {
                    self.emit_load_temp(&temp);
                    self.codegen.emit(Instruction::GetAttr(item.name.clone()));
                    let bind = item.alias.clone().unwrap_or_else(|| item.name.clone());
                    self.emit_bind_name(&bind);
                }
            }
            Stmt::Throw(e) => {
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::Throw);
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                self.gen_try(body, catches, else_block.as_ref(), top_level)?;
            }
            Stmt::Match {
                subject,
                cases,
                else_block,
            } => {
                self.gen_match(subject, cases, else_block.as_ref(), top_level)?;
            }
            Stmt::Del(target) => match target {
                DelTarget::Name(name) => {
                    self.codegen.emit(Instruction::DelName(name.clone()));
                }
                DelTarget::Index { object, index } => {
                    self.gen_expr(object)?;
                    self.gen_expr(index)?;
                    self.codegen.emit(Instruction::DelIndex);
                }
                DelTarget::Member { object, field } => {
                    self.gen_expr(object)?;
                    self.codegen.emit(Instruction::DelAttr(field.clone()));
                }
            },
            Stmt::With {
                context,
                alias,
                body,
            } => {
                self.gen_with(context, alias.as_ref(), body, top_level)?;
            }
            Stmt::Comment { .. } => {
                // 注释不生成任何指令。
            }
        }
        Ok(())
    }

    fn gen_apply_decorators(&mut self, decorators: &[Expr]) -> Result<()> {
        for deco in decorators.iter().rev() {
            self.gen_expr(deco)?;
            self.codegen.emit(Instruction::Call { argc: 1 });
        }
        Ok(())
    }

    fn gen_with(
        &mut self,
        context: &Expr,
        alias: Option<&DestructPattern>,
        body: &Block,
        as_value: bool,
    ) -> Result<()> {
        let runtime_scope = self.current_func.is_none();
        let ctx = self.codegen.fresh_temp("__with_ctx");
        let exc = self.codegen.fresh_temp("__with_exc");
        let entered = self.codegen.fresh_temp("__with_entered");
        self.gen_expr(context)?;
        self.emit_store_temp(&ctx);
        self.emit_load_temp(&ctx);
        self.codegen.emit(Instruction::GetAttr("__enter__".into()));
        self.codegen.emit(Instruction::Call { argc: 0 });
        self.emit_store_temp(&entered);
        let catch_dispatch = self.codegen.fresh_label();
        let success_cleanup = self.codegen.fresh_label();
        let suppressed = self.codegen.fresh_label();
        let try_end = self.codegen.fresh_label();
        // The catch path must keep the exception after leaving the with scope.
        // Declare its temporary outside that scope; the catch later only stores it.
        if runtime_scope {
            self.codegen.emit(Instruction::Push(Value::None));
            self.emit_store_temp(&exc);
        }
        // else_label → 成功清理；EndTry 会 PopTry 后再跳过来。
        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch_dispatch,
            else_label: success_cleanup,
            end_label: try_end,
        });
        self.handler_stack.push(OpenHandler::With {
            ctx: ctx.clone(),
            runtime_scope,
        });
        if runtime_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        // Install cleanup before binding: destructuring failure after a successful
        // __enter__ must still invoke __exit__.
        if let Some(pattern) = alias {
            self.emit_load_temp(&entered);
            self.gen_destruct_bind(pattern, true, true)?;
        }
        self.gen_block(body, as_value)?;
        if runtime_scope {
            self.block_shadows.pop();
            self.block_depth -= 1;
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::EndTry);
        self.handler_stack.pop();

        self.codegen.mark_label(success_cleanup);
        self.emit_load_temp(&ctx);
        self.codegen.emit(Instruction::Push(Value::None));
        self.codegen.emit(Instruction::Load("__with_exit__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        self.codegen.emit(Instruction::Pop);
        self.codegen.emit(Instruction::Goto(try_end));

        self.codegen.mark_label(catch_dispatch);
        self.codegen.emit(Instruction::PushExc);
        self.emit_store_temp(&exc);
        // 先弹出本层 try，再调 __exit__ / 重抛，避免重抛再次落入同一 catch 死循环。
        self.codegen.emit(Instruction::PopTry);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.emit_load_temp(&ctx);
        self.emit_load_temp(&exc);
        self.codegen.emit(Instruction::Load("__with_exit__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        // Python context-manager semantics: a truthy __exit__ result suppresses
        // the active exception; falsy results rethrow it.
        self.codegen.emit(Instruction::GotoIf(suppressed));
        self.emit_load_temp(&exc);
        self.codegen.emit(Instruction::Throw);

        self.codegen.mark_label(suppressed);
        if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }

        self.codegen.mark_label(try_end);
        Ok(())
    }

    fn gen_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        elifs: &[(Expr, Block)],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let end = self.codegen.fresh_label();
        let mut next = self.codegen.fresh_label();
        self.gen_expr(cond)?;
        self.codegen.emit(Instruction::GotoIfNot(next));
        self.gen_block(then_block, as_value)?;
        self.codegen.emit(Instruction::Goto(end));
        for (elif_cond, elif_body) in elifs {
            self.codegen.mark_label(next);
            next = self.codegen.fresh_label();
            self.gen_expr(elif_cond)?;
            self.codegen.emit(Instruction::GotoIfNot(next));
            self.gen_block(elif_body, as_value)?;
            self.codegen.emit(Instruction::Goto(end));
        }
        self.codegen.mark_label(next);
        if let Some(else_b) = else_block {
            self.gen_block(else_b, as_value)?;
        } else if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    fn gen_try(
        &mut self,
        body: &Block,
        catches: &[CatchClause],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let catch_dispatch = self.codegen.fresh_label();
        let else_label = if else_block.is_some() {
            self.codegen.fresh_label()
        } else {
            0
        };
        let try_end = self.codegen.fresh_label();

        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch_dispatch,
            else_label,
            end_label: try_end,
        });
        self.handler_stack.push(OpenHandler::Try);
        // 无 else 且作值时保留 body 结果；有 else 时成功路径走 else（与 Python 语义一致），body 不留值。
        self.gen_block(body, as_value && else_block.is_none())?;
        self.codegen.emit(Instruction::EndTry);
        // EndTry 已在运行时弹帧；catch 会在 body 前 PopTry。编译期栈在此收起。
        self.handler_stack.pop();

        self.codegen.mark_label(catch_dispatch);

        let mut body_labels = Vec::new();
        let mut first_wildcard: Option<usize> = None;

        for clause in catches {
            let body_lbl = self.codegen.fresh_label();
            body_labels.push(body_lbl);
            match &clause.pattern {
                CatchPattern::Wildcard => {
                    if first_wildcard.is_none() {
                        first_wildcard = Some(body_lbl);
                    }
                }
                CatchPattern::Bind {
                    type_name: Some(t), ..
                } => {
                    self.codegen.emit(Instruction::ExcMatch(t.clone()));
                    self.codegen.emit(Instruction::GotoIf(body_lbl));
                }
                CatchPattern::Bind {
                    type_name: None, ..
                } => {
                    if first_wildcard.is_none() {
                        first_wildcard = Some(body_lbl);
                    }
                }
            }
        }

        if let Some(wc) = first_wildcard {
            self.codegen.emit(Instruction::Goto(wc));
        } else {
            self.codegen.emit(Instruction::Rethrow);
        }

        for (clause, body_lbl) in catches.iter().zip(body_labels.iter()) {
            self.codegen.mark_label(*body_lbl);
            if let CatchPattern::Bind { name, .. } = &clause.pattern {
                self.codegen.emit(Instruction::PushExc);
                self.emit_bind_name(name);
            }
            // 先弹出本层 try，再跑 catch 体，避免 catch 内再抛落入同一 handler 死循环。
            self.codegen.emit(Instruction::PopTry);
            self.gen_block(&clause.body, as_value)?;
            self.codegen.emit(Instruction::Goto(try_end));
        }

        if else_label != 0 {
            self.codegen.mark_label(else_label);
            // EndTry 已 PopTry，else 不再被本层 handler 覆盖。
            if let Some(else_b) = else_block {
                self.gen_block(else_b, as_value)?;
            }
        }

        self.codegen.mark_label(try_end);
        Ok(())
    }

    fn gen_match(
        &mut self,
        subject: &Expr,
        cases: &[MatchCase],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let temp = self.codegen.fresh_temp("__match");
        self.gen_expr(subject)?;
        self.emit_store_temp(&temp);

        let end = self.codegen.fresh_label();
        let mut next_case = self.codegen.fresh_label();

        for case in cases {
            self.codegen.mark_label(next_case);
            next_case = self.codegen.fresh_label();
            self.gen_match_case(&temp, &case.pattern, &case.body, next_case, end, as_value)?;
        }
        self.codegen.mark_label(next_case);

        if let Some(else_b) = else_block {
            self.gen_block(else_b, as_value)?;
        } else if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    fn gen_match_case(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        body: &Block,
        fail_label: usize,
        end_label: usize,
        as_value: bool,
    ) -> Result<()> {
        if let Pattern::Or(alts) = pattern {
            let mut body_labels = Vec::new();
            for alt in alts {
                let body_lbl = self.codegen.fresh_label();
                body_labels.push(body_lbl);
                let alt_fail = self.codegen.fresh_label();
                self.gen_match_pattern_test(temp, alt, &[], alt_fail)?;
                self.codegen.emit(Instruction::Goto(body_lbl));
                self.codegen.mark_label(alt_fail);
            }
            self.codegen.emit(Instruction::Goto(fail_label));
            for (alt, body_lbl) in alts.iter().zip(body_labels.iter()) {
                self.codegen.mark_label(*body_lbl);
                self.gen_match_pattern_bindings(temp, alt, &[])?;
                self.gen_block(body, as_value)?;
                self.codegen.emit(Instruction::Goto(end_label));
            }
            return Ok(());
        }

        let body_lbl = self.codegen.fresh_label();
        self.gen_match_pattern_test(temp, pattern, &[], fail_label)?;
        self.codegen.emit(Instruction::Goto(body_lbl));
        self.codegen.mark_label(body_lbl);
        self.gen_match_pattern_bindings(temp, pattern, &[])?;
        self.gen_block(body, as_value)?;
        self.codegen.emit(Instruction::Goto(end_label));
        Ok(())
    }

    fn gen_match_pattern_test(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        path: &[usize],
        fail_label: usize,
    ) -> Result<()> {
        match pattern {
            Pattern::Destruct(pattern) => {
                self.emit_load_match_at(temp, path);
                let source = self.codegen.fresh_temp("__match_destruct_source");
                self.emit_store_temp(&source);
                self.gen_match_destruct_test(pattern, &source, temp, path, fail_label)?;
            }
            Pattern::Value(expr) => {
                self.emit_load_match_at(temp, path);
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::MatchEq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
            }
            Pattern::Bind(_) => {}
            Pattern::List(elems) | Pattern::Tuple(elems) => {
                self.emit_load_match_at(temp, path);
                self.codegen.emit(Instruction::IsList);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                self.emit_load_match_at(temp, path);
                self.codegen.emit(Instruction::ListLen);
                self.codegen
                    .emit(Instruction::PushSmall(elems.len() as i64));
                self.codegen.emit(Instruction::Eq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                for (i, elem) in elems.iter().enumerate() {
                    let mut child_path = path.to_vec();
                    child_path.push(i);
                    self.gen_match_pattern_elem_test(temp, elem, &child_path, fail_label)?;
                }
            }
            Pattern::Struct { type_name, .. } => {
                self.emit_load_match_at(temp, path);
                self.codegen
                    .emit(Instruction::IsInstance(type_name.clone()));
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
            }
            Pattern::Or(_) => {
                return Err(RuntimeError::msg("or pattern in test"));
            }
            Pattern::Call { type_name, args } => {
                self.gen_match_call_pattern_test(temp, path, type_name, args, fail_label)?;
            }
        }
        Ok(())
    }

    fn match_binding_temp(temp: &str, path: &[usize], name: &str) -> String {
        format!(
            "{temp}__binding_{}_{}",
            path.iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join("_"),
            name
        )
    }

    fn gen_match_destruct_test(
        &mut self,
        pattern: &DestructPattern,
        source: &str,
        owner: &str,
        path: &[usize],
        fail: usize,
    ) -> Result<()> {
        match pattern {
            DestructPattern::Name(name) => {
                self.emit_load_temp(source);
                self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
            }
            DestructPattern::Discard => {}
            DestructPattern::Tuple(items) | DestructPattern::List(items) => {
                let (before, rest, after) = split_destruct_elems(items)?;
                self.emit_load_temp(source);
                self.codegen.emit(Instruction::IsList);
                self.codegen.emit(Instruction::GotoIfNot(fail));
                self.emit_load_temp(source);
                self.codegen.emit(Instruction::ListLen);
                self.codegen
                    .emit(Instruction::PushSmall((before.len() + after.len()) as i64));
                self.codegen.emit(if rest.is_some() {
                    Instruction::Ge
                } else {
                    Instruction::Eq
                });
                self.codegen.emit(Instruction::GotoIfNot(fail));
                for (index, child) in before.iter().enumerate() {
                    self.emit_load_temp(source);
                    self.codegen.emit(Instruction::PushSmall(index as i64));
                    self.codegen.emit(Instruction::Index);
                    let value = self.codegen.fresh_temp("__match_child");
                    self.emit_store_temp(&value);
                    self.gen_match_destruct_test(child, &value, owner, path, fail)?;
                }
                for (index, child) in after.iter().enumerate() {
                    self.emit_load_temp(source);
                    self.codegen
                        .emit(Instruction::PushSmall(-((after.len() - index) as i64)));
                    self.codegen.emit(Instruction::Index);
                    let value = self.codegen.fresh_temp("__match_child");
                    self.emit_store_temp(&value);
                    self.gen_match_destruct_test(child, &value, owner, path, fail)?;
                }
                if let Some(DestructElem::Rest(name)) = rest {
                    self.emit_load_temp(source);
                    self.codegen
                        .emit(Instruction::PushSmall(before.len() as i64));
                    if after.is_empty() {
                        self.codegen.emit(Instruction::Push(Value::None));
                    } else {
                        self.codegen
                            .emit(Instruction::PushSmall(-(after.len() as i64)));
                    }
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.codegen.emit(Instruction::SliceGet);
                    self.codegen.emit(Instruction::Load("list".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
                }
            }
            DestructPattern::Dict { entries, rest } => {
                self.emit_load_temp(source);
                self.codegen
                    .emit(Instruction::Load("__can_unpack__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.codegen.emit(Instruction::GotoIfNot(fail));
                self.emit_load_temp(source);
                self.codegen
                    .emit(Instruction::Load("__unpack_view__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                let view = self.codegen.fresh_temp("__match_view");
                self.emit_store_temp(&view);
                for entry in entries {
                    self.emit_load_temp(&view);
                    self.codegen
                        .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    self.codegen
                        .emit(Instruction::Load("__unpack_optional__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    let option = self.codegen.fresh_temp("__match_option");
                    self.emit_store_temp(&option);
                    self.emit_load_temp(&option);
                    self.codegen.emit(Instruction::PushSmall(0));
                    self.codegen.emit(Instruction::Index);
                    if let Some(default) = &entry.default {
                        let absent = self.codegen.fresh_label();
                        let ready = self.codegen.fresh_label();
                        self.codegen.emit(Instruction::GotoIfNot(absent));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::Goto(ready));
                        self.codegen.mark_label(absent);
                        self.gen_expr(default)?;
                        self.codegen.mark_label(ready);
                    } else {
                        self.codegen.emit(Instruction::GotoIfNot(fail));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                    }
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, &entry.binding));
                }
                if let Some(name) = rest {
                    self.emit_load_temp(&view);
                    for entry in entries {
                        self.codegen
                            .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    }
                    self.codegen.emit(Instruction::VecNew(entries.len()));
                    self.codegen
                        .emit(Instruction::Load("__unpack_rest__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
                }
            }
        }
        Ok(())
    }

    fn resolve_match_type_name(&self, type_name: &str) -> String {
        if self.program.struct_defs.contains_key(type_name)
            || self.program.variant_defs.contains_key(type_name)
        {
            return type_name.to_string();
        }
        if let Some((vname, cname)) = type_name.rsplit_once('.') {
            // 导入方 compile unit 没有 variant_defs，仍按内部 case-struct 名匹配。
            let canonical = if !self.program.variant_defs.contains_key(vname)
                && matches!(vname, "Result" | "Option" | "Either")
            {
                format!("std.variants.{vname}")
            } else {
                vname.to_string()
            };
            return crate::enum_variant::case_struct_name(&canonical, cname);
        }
        type_name.to_string()
    }

    fn gen_match_call_pattern_test(
        &mut self,
        temp: &str,
        path: &[usize],
        type_name: &str,
        args: &[Pattern],
        fail_label: usize,
    ) -> Result<()> {
        if self.program.variant_defs.contains_key(type_name) {
            self.emit_load_match_at(temp, path);
            self.codegen
                .emit(Instruction::Push(Value::type_ref(type_name.to_string())));
            self.codegen
                .emit(Instruction::Load("__variant_is__".into()));
            self.codegen.emit(Instruction::Call { argc: 2 });
            self.codegen.emit(Instruction::GotoIfNot(fail_label));
            if let Some(inner) = args.first() {
                let payload_temp = Self::match_binding_temp(temp, path, "__payload");
                self.emit_load_match_at(temp, path);
                self.codegen
                    .emit(Instruction::Load("__variant_payload__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.emit_store_temp(&payload_temp);
                self.gen_match_pattern_test(&payload_temp, inner, &[], fail_label)?;
            }
            return Ok(());
        }
        let resolved = self.resolve_match_type_name(type_name);
        self.emit_load_match_at(temp, path);
        self.codegen.emit(Instruction::IsInstance(resolved.clone()));
        self.codegen.emit(Instruction::GotoIfNot(fail_label));
        if let Some(sdef) = self.program.struct_defs.get(&resolved).cloned() {
            let field_names = sdef.fields.clone();
            if args.len() != field_names.len() {
                return Err(RuntimeError::value_err("case pattern arity mismatch"));
            }
            for (i, arg) in args.iter().enumerate() {
                match arg {
                    Pattern::Bind(_) => {}
                    other => {
                        let fname = &field_names[i];
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__field_{i}"));
                        self.emit_load_match_at(temp, path);
                        self.codegen.emit(Instruction::GetAttr(fname.clone()));
                        self.emit_store_temp(&field_temp);
                        self.gen_match_pattern_test(&field_temp, other, &[], fail_label)?;
                    }
                }
            }
        } else {
            for (i, arg) in args.iter().enumerate() {
                match arg {
                    Pattern::Bind(_) => {}
                    other => {
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__slot_{i}"));
                        self.emit_load_match_slot(temp, path, i)?;
                        self.emit_store_temp(&field_temp);
                        self.gen_match_pattern_test(&field_temp, other, &[], fail_label)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_load_match_slot(&mut self, temp: &str, path: &[usize], index: usize) -> Result<()> {
        self.emit_load_match_at(temp, path);
        self.codegen.emit(Instruction::PushSmall(index as i64));
        self.codegen
            .emit(Instruction::Load("__struct_slot__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        Ok(())
    }

    fn gen_match_pattern_elem_test(
        &mut self,
        temp: &str,
        elem: &PatternElem,
        path: &[usize],
        fail_label: usize,
    ) -> Result<()> {
        match elem {
            PatternElem::Bind(_) => Ok(()),
            PatternElem::Nested(pat) => self.gen_match_pattern_test(temp, pat, path, fail_label),
            PatternElem::Value(expr) => {
                self.emit_load_match_at(temp, path);
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::MatchEq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                Ok(())
            }
        }
    }

    fn gen_match_pattern_bindings(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        path: &[usize],
    ) -> Result<()> {
        match pattern {
            Pattern::Destruct(pattern) => {
                for name in pattern.bound_names() {
                    self.emit_load_temp(&Self::match_binding_temp(temp, path, &name));
                    self.emit_bind_name(&name);
                }
            }
            Pattern::Bind(name) => {
                self.emit_load_match_at(temp, path);
                self.emit_bind_name(name);
            }
            Pattern::List(elems) | Pattern::Tuple(elems) => {
                for (i, elem) in elems.iter().enumerate() {
                    let mut child_path = path.to_vec();
                    child_path.push(i);
                    self.gen_match_pattern_elem_bindings(temp, elem, &child_path)?;
                }
            }
            Pattern::Struct { fields, .. } => {
                for field in fields {
                    self.emit_load_match_at(temp, path);
                    self.codegen.emit(Instruction::GetAttr(field.clone()));
                    self.emit_bind_name(field);
                }
            }
            Pattern::Or(_alts) => {
                return Err(RuntimeError::msg("or pattern in bindings"));
            }
            Pattern::Call { type_name, args } => {
                if self.program.variant_defs.contains_key(type_name) {
                    if let Some(inner) = args.first() {
                        let payload_temp = Self::match_binding_temp(temp, path, "__payload");
                        self.emit_load_match_at(temp, path);
                        self.codegen
                            .emit(Instruction::Load("__variant_payload__".into()));
                        self.codegen.emit(Instruction::Call { argc: 1 });
                        self.emit_store_temp(&payload_temp);
                        self.gen_match_pattern_bindings(&payload_temp, inner, &[])?;
                    }
                } else if let Some(sdef) = self
                    .program
                    .struct_defs
                    .get(&self.resolve_match_type_name(type_name))
                    .cloned()
                {
                    let field_names = sdef.fields.clone();
                    if args.len() != field_names.len() {
                        return Err(RuntimeError::value_err("case pattern arity mismatch"));
                    }
                    for (i, arg) in args.iter().enumerate() {
                        let fname = &field_names[i];
                        match arg {
                            Pattern::Bind(bind_name) => {
                                self.emit_load_match_at(temp, path);
                                self.codegen.emit(Instruction::GetAttr(fname.clone()));
                                self.emit_bind_name(bind_name);
                            }
                            other => {
                                let field_temp =
                                    Self::match_binding_temp(temp, path, &format!("__field_{i}"));
                                self.emit_load_match_at(temp, path);
                                self.codegen.emit(Instruction::GetAttr(fname.clone()));
                                self.emit_store_temp(&field_temp);
                                self.gen_match_pattern_bindings(&field_temp, other, &[])?;
                            }
                        }
                    }
                } else {
                    for (i, arg) in args.iter().enumerate() {
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__slot_{i}"));
                        self.emit_load_match_slot(temp, path, i)?;
                        self.emit_store_temp(&field_temp);
                        match arg {
                            Pattern::Bind(bind_name) => {
                                self.emit_load_temp(&field_temp);
                                self.emit_bind_name(bind_name);
                            }
                            other => {
                                self.gen_match_pattern_bindings(&field_temp, other, &[])?;
                            }
                        }
                    }
                }
            }
            Pattern::Value(_) => {}
        }
        Ok(())
    }

    fn gen_enum_decl(
        &mut self,
        name: &str,
        members: &[EnumMemberDecl],
        methods: &[EnumMethodDecl],
        visibility: Visibility,
        top_level: bool,
    ) -> Result<()> {
        let mut generate_func = None;
        let mut def_methods: HashMap<String, Arc<FunctionObject>> = HashMap::new();

        for method in methods {
            crate::enum_variant::validate_enum_method(method)?;
            let full_name = format!("{name}.{}", method.name);
            let func = self.compile_function(
                &full_name,
                &method.params,
                &method.body,
                CompileFnExtras {
                    return_type: None,
                    return_strong: false,
                    return_wrapper: None,
                    captured_names: HashSet::new(),
                    is_generator: false,
                    display_name: None,
                },
            )?;
            if method.name == "__generate__" {
                generate_func = Some(Arc::new(func));
            } else {
                def_methods.insert(method.name.clone(), Arc::new(func));
            }
        }

        if let Some(gen_func) = generate_func {
            self.emit_enum_all_dict(members)?;
            self.codegen
                .emit(Instruction::Push(Value::Function(gen_func)));
            self.codegen.emit(Instruction::Call { argc: 1 });
            let values_temp = self.codegen.fresh_temp("__enum_values");
            self.emit_store_temp(&values_temp);
            self.codegen
                .emit(Instruction::Push(Value::type_ref(name.to_string())));
            for m in members {
                self.codegen
                    .emit(Instruction::Push(Value::Text(m.name.clone())));
            }
            self.codegen.emit(Instruction::VecNew(members.len()));
            self.emit_load_temp(&values_temp);
            self.codegen
                .emit(Instruction::Load("__finalize_enum__".into()));
            self.codegen.emit(Instruction::Call { argc: 3 });
        } else {
            let member_infos =
                crate::enum_variant::default_enum_values(members, &self.const_context)?;
            let mut def = crate::value::EnumDef {
                name: name.to_string(),
                members: member_infos,
                methods: def_methods,
            };
            for (mname, func) in
                crate::enum_variant::builtin_enum_method_entries(name, &Arc::new(def.clone()))
            {
                def.methods.insert(mname, func);
            }
            self.program
                .enum_defs
                .insert(name.to_string(), Arc::new(def));
        }

        self.codegen
            .emit(Instruction::Push(Value::type_ref(name.to_string())));
        self.codegen.emit(Instruction::NewVar {
            name: name.to_string(),
            is_const: false,
        });
        self.emit_store_name(name);
        self.maybe_register_export(visibility, name, top_level);
        Ok(())
    }

    fn emit_enum_all_dict(&mut self, members: &[EnumMemberDecl]) -> Result<()> {
        // 正序压栈；`DictNew` 会恢复正序插入，成员表因此保持声明顺序。
        for m in members {
            self.codegen
                .emit(Instruction::Push(Value::Text(m.name.clone())));
            if let Some(expr) = &m.value {
                let num = crate::enum_variant::eval_const_num(expr, &self.const_context)?;
                self.codegen.emit(Instruction::Push(Value::Num(num)));
            } else {
                self.codegen.emit(Instruction::Push(Value::None));
            }
        }
        self.codegen.emit(Instruction::DictNew(members.len()));
        Ok(())
    }

    fn emit_load_module_ref(&mut self, module: &ModuleRef) {
        match module {
            ModuleRef::Qualified(parts) => {
                self.codegen.emit(Instruction::FindMod(parts.clone()));
            }
            ModuleRef::FilePath { path, attrs } => {
                self.codegen.emit(Instruction::FindModFile(path.clone()));
                for attr in attrs {
                    self.codegen.emit(Instruction::GetAttr(attr.clone()));
                }
            }
        }
    }

    fn gen_fstring(&mut self, parts: &[FStringPart]) -> Result<()> {
        if parts.is_empty() {
            self.codegen
                .emit(Instruction::Push(Value::Text(String::new())));
            return Ok(());
        }
        let mut first = true;
        for part in parts {
            match part {
                FStringPart::Text(s) => {
                    self.codegen.emit(Instruction::Push(Value::Text(s.clone())));
                }
                FStringPart::Expr(expr) => {
                    self.gen_expr(expr)?;
                    self.codegen.emit(Instruction::Load("str".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                }
                FStringPart::Formatted { expr, spec } => {
                    self.gen_expr(expr)?;
                    self.codegen
                        .emit(Instruction::Push(Value::Text(spec.clone())));
                    self.codegen
                        .emit(Instruction::Load("__format_spec__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                }
            }
            if first {
                first = false;
            } else {
                self.codegen.emit(Instruction::Add);
            }
        }
        Ok(())
    }

    fn gen_variant_decl(
        &mut self,
        name: &str,
        type_params: &[(String, Option<Expr>)],
        cases: &[VariantCaseDecl],
        visibility: Visibility,
        top_level: bool,
    ) {
        let (vdef, struct_defs) =
            crate::enum_variant::build_variant_def(name, type_params.to_vec(), cases);
        self.program.variant_defs.insert(name.to_string(), vdef);
        for (sname, sdef) in struct_defs {
            self.program.struct_defs.insert(sname, sdef);
        }
        self.codegen
            .emit(Instruction::Push(Value::type_ref(name.to_string())));
        self.codegen.emit(Instruction::NewVar {
            name: name.to_string(),
            is_const: false,
        });
        self.emit_store_name(name);
        self.maybe_register_export(visibility, name, top_level);
    }

    fn gen_match_pattern_elem_bindings(
        &mut self,
        temp: &str,
        elem: &PatternElem,
        path: &[usize],
    ) -> Result<()> {
        match elem {
            PatternElem::Bind(name) => {
                self.emit_load_match_at(temp, path);
                self.emit_bind_name(name);
                Ok(())
            }
            PatternElem::Nested(pat) => self.gen_match_pattern_bindings(temp, pat, path),
            PatternElem::Value(_) => Ok(()),
        }
    }

    fn emit_load_match_at(&mut self, temp: &str, path: &[usize]) {
        self.emit_load_temp(temp);
        for &idx in path {
            self.codegen.emit(Instruction::PushSmall(idx as i64));
            self.codegen.emit(Instruction::Index);
        }
    }

    fn gen_block(&mut self, block: &Block, keep_last_value: bool) -> Result<()> {
        self.push_type_scope();
        let last_value_idx = block
            .iter()
            .rposition(|s| !matches!(s.stmt, Stmt::Comment { .. }));
        let produces_value =
            last_value_idx.is_some_and(|i| Self::stmt_yields_value(&block[i].stmt));
        self.gen_block_range(block, 0, keep_last_value && produces_value, last_value_idx)?;
        if keep_last_value && !produces_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.pop_type_scope();
        Ok(())
    }

    fn gen_block_range(
        &mut self,
        block: &Block,
        start: usize,
        keep_last_value: bool,
        last_value_idx: Option<usize>,
    ) -> Result<()> {
        let mut i = start;
        while i < block.len() {
            if let Stmt::Defer(body) = &block[i].stmt {
                self.validate_defer_body(body)?;
                return self.gen_defer_region(block, i + 1, body, keep_last_value, last_value_idx);
            }
            let keep = keep_last_value && Some(i) == last_value_idx;
            self.gen_stmt(&block[i], keep)?;
            i += 1;
        }
        Ok(())
    }

    fn gen_defer_region(
        &mut self,
        block: &Block,
        rest_start: usize,
        cleanup: &Block,
        keep_last_value: bool,
        last_value_idx: Option<usize>,
    ) -> Result<()> {
        let catch = self.codegen.fresh_label();
        let success = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch,
            else_label: success,
            end_label: end,
        });
        self.handler_stack.push(OpenHandler::Defer {
            body: cleanup.clone(),
        });
        self.gen_block_range(block, rest_start, keep_last_value, last_value_idx)?;
        self.codegen.emit(Instruction::EndTry);
        self.handler_stack.pop();

        self.codegen.mark_label(success);
        self.gen_block(cleanup, false)?;
        self.codegen.emit(Instruction::Goto(end));

        self.codegen.mark_label(catch);
        // PopTry clears active_exception. Keep the original exception on the
        // operand stack while cleanup executes, then throw it into the outer
        // handler without popping that handler as Rethrow would do.
        self.codegen.emit(Instruction::PushExc);
        self.codegen.emit(Instruction::PopTry);
        self.gen_block(cleanup, false)?;
        self.codegen.emit(Instruction::Throw);
        self.codegen.mark_label(end);
        Ok(())
    }

    fn validate_defer_body(&self, block: &Block) -> Result<()> {
        fn invalid(stmt: &Stmt) -> bool {
            match stmt {
                Stmt::Return(_)
                | Stmt::Break(_)
                | Stmt::Continue(_)
                | Stmt::Yield(_)
                | Stmt::YieldFrom(_) => true,
                Stmt::If {
                    then_block,
                    elifs,
                    else_block,
                    ..
                } => {
                    then_block.iter().any(|s| invalid(&s.stmt))
                        || elifs
                            .iter()
                            .any(|(_, b)| b.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::While { body, .. }
                | Stmt::Loop { body, .. }
                | Stmt::Block(body)
                | Stmt::Defer(body)
                | Stmt::With { body, .. } => body.iter().any(|s| invalid(&s.stmt)),
                Stmt::For {
                    body, else_block, ..
                } => {
                    body.iter().any(|s| invalid(&s.stmt))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::Try {
                    body,
                    catches,
                    else_block,
                } => {
                    body.iter().any(|s| invalid(&s.stmt))
                        || catches
                            .iter()
                            .any(|c| c.body.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::Match {
                    cases, else_block, ..
                } => {
                    cases
                        .iter()
                        .any(|c| c.body.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                _ => false,
            }
        }
        if block.iter().any(|s| invalid(&s.stmt)) {
            return Err(RuntimeError::msg(
                "defer body cannot contain return, break, continue, or yield",
            ));
        }
        Ok(())
    }

    /// 作为「块的值」时，这些语句能把结果留在操作数栈顶。
    const fn stmt_yields_value(stmt: &Stmt) -> bool {
        matches!(
            stmt,
            Stmt::Expr(_)
                | Stmt::If { .. }
                | Stmt::Match { .. }
                | Stmt::Try { .. }
                | Stmt::Block(_)
                | Stmt::With { .. }
        )
    }

    fn fresh_subprogram(&self) -> CompiledProgram {
        let mut program = CompiledProgram::new();
        program.struct_defs.clone_from(&self.program.struct_defs);
        program.enum_defs.clone_from(&self.program.enum_defs);
        program.variant_defs.clone_from(&self.program.variant_defs);
        program.protocols.clone_from(&self.program.protocols);
        program
            .generic_functions
            .clone_from(&self.program.generic_functions);
        program
    }

    fn specialization_key(name: &str, type_args: &[Value]) -> String {
        format!(
            "{name}${}",
            type_args
                .iter()
                .map(type_value_display)
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    fn instantiate_generic(
        &mut self,
        name: &str,
        type_args: Vec<Value>,
    ) -> Result<Arc<FunctionObject>> {
        let template = self
            .program
            .generic_functions
            .get(name)
            .cloned()
            .ok_or_else(|| RuntimeError::msg(format!("unknown generic function `{name}`")))?;
        let ctx = TypeCheckContext::from_program(&self.program);
        let func = Self::specialize_generic_template(
            &template,
            &type_args,
            &ctx,
            &mut self.program.functions,
        )?;
        Ok(func)
    }

    /// 运行时 / REPL：由模板与类型实参生成单态函数（写入 `cache`）。
    pub fn specialize_generic_template(
        template: &GenericFunctionTemplate,
        type_args: &[Value],
        ctx: &TypeCheckContext,
        cache: &mut HashMap<String, Arc<FunctionObject>>,
    ) -> Result<Arc<FunctionObject>> {
        if type_args.len() != template.type_params.len() {
            return Err(RuntimeError::type_err(format!(
                "generic function `{}` expects {} type argument(s), got {}",
                template.name,
                template.type_params.len(),
                type_args.len()
            )));
        }
        let key = Self::specialization_key(&template.name, type_args);
        if let Some(existing) = cache.get(&key) {
            return Ok(existing.clone());
        }
        for (i, (_tp_name, bound)) in template.type_params.iter().enumerate() {
            if let Some(b) = bound {
                protocol::check_type_bound_ctx(ctx, &type_args[i], b)?;
            }
        }
        let subs = monomorph::type_substitution_map(&template.type_params, type_args);
        let type_names = monomorph::type_name_map(&template.type_params, type_args);
        let params: Vec<FuncParam> = template
            .params
            .iter()
            .map(|p| monomorph::substitute_func_param(p, &subs, &type_names))
            .collect();
        let body = monomorph::substitute_block(&template.body, &type_names);
        let return_type = template
            .return_type
            .as_ref()
            .map(|t| monomorph::substitute_type_expr(t, &subs));
        let return_wrapper = template
            .return_wrapper
            .as_ref()
            .map(|e| monomorph::substitute_expr(e, &type_names));
        Self::specialize_generic_template_in(
            Self::new(),
            template,
            ctx,
            cache,
            key,
            params,
            body,
            return_type,
            return_wrapper,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn specialize_generic_template_in(
        mut gen: Self,
        template: &GenericFunctionTemplate,
        ctx: &TypeCheckContext,
        cache: &mut HashMap<String, Arc<FunctionObject>>,
        key: String,
        params: Vec<FuncParam>,
        body: crate::ast::Block,
        return_type: Option<Expr>,
        return_wrapper: Option<Expr>,
    ) -> Result<Arc<FunctionObject>> {
        gen.program.struct_defs.clone_from(&ctx.struct_defs);
        gen.program.protocols.clone_from(&ctx.protocols);
        gen.program.functions.clone_from(cache);
        let func = gen.compile_function(
            &key,
            &params,
            &body,
            CompileFnExtras {
                return_type: return_type.as_ref(),
                return_strong: template.return_strong,
                return_wrapper,
                captured_names: HashSet::new(),
                is_generator: template.is_generator,
                display_name: template.display_name.clone(),
            },
        )?;
        let mut func = func;
        if func.source.is_none() {
            func.source = template.source.clone();
            func.source_file = template.source_file.clone();
        }
        let func = Arc::new(func);
        cache.insert(key, func.clone());
        Ok(func)
    }

    fn try_emit_generic_call(&mut self, callee: &Expr, args: &[CallArg]) -> Result<bool> {
        let resolved = match &callee.kind {
            ExprKind::Index { object, index } => {
                let ExprKind::Var(name) = &object.kind else {
                    return Ok(false);
                };
                if !self.program.generic_functions.contains_key(name) {
                    return Ok(false);
                }
                let type_args =
                    monomorph::type_args_from_index_expr(index).map_err(RuntimeError::msg)?;
                (name.clone(), type_args)
            }
            ExprKind::Var(name) => {
                if !self.program.generic_functions.contains_key(name) {
                    return Ok(false);
                }
                let template = self.program.generic_functions[name].clone();
                let type_args = self.infer_generic_type_args(&template, args)?;
                (name.clone(), type_args)
            }
            _ => return Ok(false),
        };
        let func = self.instantiate_generic(&resolved.0, resolved.1)?;
        for a in args {
            self.gen_expr(&a.value)?;
        }
        self.codegen.emit(Instruction::Push(Value::Function(func)));
        self.codegen.emit(Instruction::ResolveFuncTypes);
        self.codegen.emit(Instruction::Call { argc: args.len() });
        Ok(true)
    }

    fn infer_generic_type_args(
        &self,
        template: &GenericFunctionTemplate,
        args: &[CallArg],
    ) -> Result<Vec<Value>> {
        monomorph::infer_type_args_from_arg_exprs(
            &template.name,
            &template.type_params,
            &template.params,
            args,
            |e| self.infer_type_from_arg(e),
        )
        .map_err(RuntimeError::msg)
    }

    fn infer_type_from_arg(&self, expr: &Expr) -> Option<Value> {
        if let Some(ty) = monomorph::infer_type_from_expr(expr, "x") {
            return Some(ty);
        }
        match &expr.kind {
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Var(name) = &callee.kind {
                    if self.program.struct_defs.contains_key(name) {
                        return Some(Value::type_ref(name.clone()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn compile_function(
        &mut self,
        name: &str,
        params: &[FuncParam],
        body: &Block,
        extras: CompileFnExtras<'_>,
    ) -> Result<FunctionObject> {
        let cooperative_cancel = crate::frontend::function_descriptors::has_cancel_flag(body);
        let CompileFnExtras {
            return_type,
            return_strong,
            return_wrapper,
            captured_names,
            is_generator,
            display_name,
        } = extras;
        let mut local_slots = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            local_slots.insert(p.name.clone(), i);
        }
        // 为闭包捕获预留局部槽，避免 `let`/`BindFast` 覆盖捕获的 Cell。
        let mut captured_ordered: Vec<String> = captured_names.iter().cloned().collect();
        captured_ordered.sort();
        let mut next_local_slot = params.len();
        for name in &captured_ordered {
            if !local_slots.contains_key(name) {
                local_slots.insert(name.clone(), next_local_slot);
                next_local_slot += 1;
            }
        }
        let wrapper_for_func = return_wrapper.clone();
        let mut sub = Self {
            codegen: Codegen::new(),
            program: self.fresh_subprogram(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_names: Vec::new(),
            loop_handler_depths: Vec::new(),
            loop_owns_stack_counter: Vec::new(),
            loop_owns_iterator: Vec::new(),
            handler_stack: Vec::new(),
            type_env: vec![HashMap::new()],
            macro_depth: self.macro_depth,
            match_expr_ends: Vec::new(),
            local_slots: Some(local_slots),
            next_local_slot,
            declared_temps: HashSet::new(),
            global_index: self.global_index.clone(),
            next_global_sym: self.next_global_sym,
            codegen_error: None,
            current_func: Some(name.to_string()),
            block_depth: 0,
            captured_names,
            current_return_wrapper: return_wrapper,
            yielding: is_generator,
            block_shadows: Vec::new(),
            block_declared: HashSet::new(),
            escaped_block_names: HashSet::new(),
            const_context: self.const_context.clone(),
        };
        for p in params {
            if let (Some(ty), true) = (&p.type_expr, p.type_strong) {
                sub.bind_type(&p.name, ty.clone(), true);
            }
            if let Some(pattern) = &p.pattern {
                sub.emit_load_name(&p.name);
                sub.gen_destruct_bind(pattern, true, true)?;
            }
        }
        // 隐式返回：块末尾产生值的语句（表达式 / if / match / …）留在栈上并 Ret；
        // 显式 `return` / `return expr` 仍走 Return；空 `return` → none。
        sub.gen_block(body, true)?;
        sub.gen_return_from_tos()?;
        if let Some(err) = sub.codegen_error.take() {
            return Err(err);
        }
        sub.codegen.patch_labels().map_err(RuntimeError::msg)?;
        let mut body = std::mem::take(&mut sub.codegen.code);
        let entry_env: Vec<Option<crate::specialize::Tag>> = params
            .iter()
            .map(|p| match (&p.type_expr, p.type_strong) {
                (Some(ty), true) => crate::specialize::tag_from_strong_type(ty),
                _ => None,
            })
            .collect();
        crate::specialize::specialize_with_entry(&mut body, &entry_env);
        let (compacted_body, body_remap) = crate::opcode::compact_bytecode(body);
        let (fused_body, body_remap2) = crate::opcode::peephole_fuse(compacted_body);
        body = fused_body;
        crate::stack_effect::verify_compiled(name, &body)?;
        let lm = crate::opcode::compact_parallel(&sub.codegen.line_map, &body_remap);
        let func_line_map = crate::opcode::compact_parallel(&lm, &body_remap2);
        let cm = crate::opcode::compact_parallel(&sub.codegen.column_map, &body_remap);
        let func_column_map = crate::opcode::compact_parallel(&cm, &body_remap2);
        // 子编译器的 `global_names` 可能含空洞：struct/原始类型经 `Push(type_ref)`
        // 不写入名字表，而 `len` 等仍占后续 `LoadGlobal` 下标 → `["", "len", …]`。
        // 不可对空串调用 `global_slot`（会偷占槽位），也不可把 `next_global_sym`
        // 回退到子编译器值（会与已合并槽冲突），否则随后的函数名
        // `StoreGlobal` 写到错误槽，`RegisterExport` 读到仍为 `none` 的绑定。
        let func_global_names = sub.program.global_names.clone();
        for name in &func_global_names {
            if name.is_empty() {
                continue;
            }
            self.global_slot(name);
        }
        if let Some(err) = self.codegen_error.take() {
            return Err(err);
        }
        self.next_global_sym = self.next_global_sym.max(sub.next_global_sym);
        let uses_name_map = crate::opcode::function_uses_name_map(&body);
        let track_frames = return_strong || crate::opcode::function_uses_try(&body);
        let flexible_params = params
            .iter()
            .any(|p| p.default_expr.is_some() || p.is_variadic || p.is_kwvariadic);
        let lightweight = !cooperative_cancel
            && !flexible_params
            && crate::opcode::function_lightweight(
                &body,
                uses_name_map,
                track_frames,
                return_strong,
            );
        let needs_arg_checks = params.iter().any(|p| p.type_strong || p.implicit);
        let hot = crate::hot_code::HotCode::encode(&body);
        let variadic_param_index = params.iter().position(|p| p.is_variadic);
        let kwvariadic_param_index = params.iter().position(|p| p.is_kwvariadic);
        let defaults: Vec<Option<Value>> = params
            .iter()
            .map(|p| p.default_expr.as_ref().and_then(const_default_value))
            .collect();
        // LoadGlobal 下标相对本函数编译时的名字表，必须与 module_env 一致；
        // 不可改用整脚本 global_names（REPL / 单态化时下标会错位）。
        let module_env = if func_global_names.is_empty() {
            None
        } else {
            Some(Arc::new(crate::opcode::ModuleGlobalEnv {
                global_names: func_global_names,
                globals: std::sync::Arc::new(crate::shared::SyncCell::new(HashMap::new())),
                package_id: String::new(),
                finalized: false,
            }))
        };
        let lw = lightweight && !is_generator;
        let has_defaults = defaults.iter().any(std::option::Option::is_some);
        let hot_call_argc = FunctionObject::compute_hot_call_argc(
            lw,
            is_generator,
            needs_arg_checks,
            params.len(),
            false,
            variadic_param_index.is_some(),
            kwvariadic_param_index.is_some(),
            has_defaults,
        );
        self.program.functions.extend(sub.program.functions);
        self.program.macros.extend(sub.program.macros);
        self.program.struct_defs.extend(sub.program.struct_defs);
        self.program.enum_defs.extend(sub.program.enum_defs);
        self.program.variant_defs.extend(sub.program.variant_defs);
        self.program.protocols.extend(sub.program.protocols);
        self.program
            .overload_tables
            .extend(sub.program.overload_tables);
        self.program
            .generic_functions
            .extend(sub.program.generic_functions);
        Ok(FunctionObject {
            hot,
            entry_pc: 0,
            frame_slots: sub.next_local_slot,
            fast_locals: sub.next_local_slot,
            entry_label: 0,
            hot_call_argc,
            flags: crate::opcode::FuncFlags::pack(
                lw,
                needs_arg_checks,
                is_generator,
                track_frames,
                uses_name_map,
                return_strong,
                false,
                false,
            ),
            name: name.to_string(),
            display_name,
            cooperative_cancel,
            params: params.to_vec(),
            body: Arc::new(body),
            line_map: Arc::new(func_line_map),
            column_map: Arc::new(func_column_map),
            variadic_param_index,
            kwvariadic_param_index,
            defaults,
            captured: None,
            return_type: return_type.cloned(),
            return_wrapper: wrapper_for_func,
            param_types: Vec::new(),
            return_type_value: None,
            module_env,
            source: None,
            source_file: "<script>".into(),
        })
    }

    /// 非局部退出前补发打开的 try/with 清理（`down_to..` 段，自内向外）。
    fn emit_handler_exit_cleanups(&mut self, down_to: usize) {
        let handlers: Vec<OpenHandler> = self.handler_stack[down_to..].to_vec();
        for h in handlers.into_iter().rev() {
            match h {
                OpenHandler::Try => {
                    self.codegen.emit(Instruction::PopTry);
                }
                OpenHandler::With { ctx, runtime_scope } => {
                    self.codegen.emit(Instruction::PopTry);
                    if runtime_scope {
                        self.codegen.emit(Instruction::LeaveScope);
                    }
                    self.emit_load_temp(&ctx);
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.codegen.emit(Instruction::Load("__with_exit__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    self.codegen.emit(Instruction::Pop);
                }
                OpenHandler::Defer { body } => {
                    self.codegen.emit(Instruction::PopTry);
                    // 已在注册时验证不含非局部控制流；普通表达式会自行 Pop，
                    // 因而不会破坏栈上暂存的返回值。
                    if let Err(error) = self.gen_block(&body, false) {
                        self.codegen_error = Some(error);
                    }
                }
            }
        }
    }

    /// `return` 前丢掉仍压在栈上的计数循环计数器。
    /// `keep_tos`：栈顶已是返回值，需先挪开再弹计数器。
    fn emit_discard_loop_stack_counters(&mut self, keep_tos: bool) {
        let n = self
            .loop_owns_stack_counter
            .iter()
            .filter(|&&owns| owns)
            .count();
        if n == 0 {
            return;
        }
        if keep_tos {
            let tmp = self.codegen.fresh_temp("__ret_keep");
            self.emit_store_temp(&tmp);
            for _ in 0..n {
                self.codegen.emit(Instruction::Pop);
            }
            self.emit_load_temp(&tmp);
        } else {
            for _ in 0..n {
                self.codegen.emit(Instruction::Pop);
            }
        }
    }

    fn gen_return_expr(&mut self, expr: Option<&Expr>) -> Result<()> {
        if let (Some(e), Some(slots)) = (expr, self.local_slots.as_ref()) {
            if let ExprKind::Var(name) = &e.kind {
                if self.current_return_wrapper.is_none() {
                    if let Some(&slot) = slots.get(name.as_str()) {
                        if let Some(end) = self.match_expr_ends.last().copied() {
                            self.emit_handler_exit_cleanups(0);
                            self.emit_discard_loop_stack_counters(false);
                            self.codegen.emit(Instruction::LoadFast(slot));
                            self.codegen.emit(Instruction::Goto(end));
                        } else {
                            self.emit_handler_exit_cleanups(0);
                            self.emit_discard_loop_stack_counters(false);
                            self.codegen.emit(Instruction::RetFast(slot));
                        }
                        return Ok(());
                    }
                }
            }
        }
        if let Some(e) = expr {
            self.gen_expr(e)?;
        } else {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.gen_return_from_tos()
    }

    /// 操作数栈顶已是返回值（隐式末尾表达式 / 已求值的 return 表达式）。
    fn gen_return_from_tos(&mut self) -> Result<()> {
        if let Some(wrapper) = self.current_return_wrapper.clone() {
            // 解析期已将包装器中的 `_` 替换为 `__ret_wrapper_val`。
            let slot = self.ensure_local_slot(RET_WRAPPER_VAL);
            self.codegen.emit(Instruction::StoreFast(slot));
            self.gen_expr(&wrapper)?;
        }
        if let Some(end) = self.match_expr_ends.last().copied() {
            self.emit_handler_exit_cleanups(0);
            self.emit_discard_loop_stack_counters(true);
            self.codegen.emit(Instruction::Goto(end));
        } else {
            self.emit_handler_exit_cleanups(0);
            self.emit_discard_loop_stack_counters(true);
            self.codegen.emit(Instruction::Ret);
        }
        Ok(())
    }

    fn compile_macro(
        &mut self,
        name: &str,
        params: &[MacroParam],
        body: &Block,
    ) -> Result<MacroObject> {
        let mut sub = Self {
            codegen: Codegen::new(),
            program: self.fresh_subprogram(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_names: Vec::new(),
            loop_handler_depths: Vec::new(),
            loop_owns_stack_counter: Vec::new(),
            loop_owns_iterator: Vec::new(),
            handler_stack: Vec::new(),
            type_env: vec![HashMap::new()],
            macro_depth: self.macro_depth + 1,
            match_expr_ends: Vec::new(),
            local_slots: None,
            next_local_slot: 0,
            declared_temps: HashSet::new(),
            global_index: self.global_index.clone(),
            next_global_sym: self.next_global_sym,
            codegen_error: None,
            current_func: None,
            block_depth: 0,
            captured_names: HashSet::new(),
            current_return_wrapper: None,
            yielding: false,
            block_shadows: Vec::new(),
            block_declared: HashSet::new(),
            escaped_block_names: HashSet::new(),
            const_context: self.const_context.clone(),
        };
        sub.gen_block(body, false)?;
        if let Some(err) = sub.codegen_error.take() {
            return Err(err);
        }
        sub.codegen.emit(Instruction::Push(Value::None));
        sub.codegen.emit(Instruction::Ret);
        sub.codegen.patch_labels().map_err(RuntimeError::msg)?;

        let mut mac = MacroObject::new(name, params.to_vec(), sub.codegen.code);
        let func = Arc::make_mut(&mut mac.function);
        func.line_map = Arc::new(sub.codegen.line_map);
        func.column_map = Arc::new(sub.codegen.column_map);
        func.module_env = Some(Arc::new(crate::opcode::ModuleGlobalEnv {
            global_names: sub.program.global_names,
            globals: Arc::new(crate::shared::SyncCell::new(HashMap::new())),
            package_id: String::new(),
            finalized: false,
        }));
        Ok(mac)
    }

    fn gen_macro_callee(&mut self, callee: &Expr) -> Result<()> {
        match &callee.kind {
            ExprKind::Var(name) => {
                self.codegen.emit(Instruction::LoadMacro(name.clone()));
            }
            _ => self.gen_expr(callee)?,
        }
        Ok(())
    }

    /// 宏体内将解析期冻结的 AST 实参重新物化：参数名克隆存活绑定，
    /// 嵌套 `{...}` 经 `__ast_macro_call__` 组合，字面量保持冻结。
    fn gen_materialize_frozen_ast_arg(&mut self, node: &runtime_ast::RuntimeAstNode) -> Result<()> {
        use crate::runtime_ast::AstNodeKind;
        match node.kind {
            AstNodeKind::VarRef => {
                self.codegen.emit(Instruction::Load(node.text.clone()));
                self.codegen.emit(Instruction::Load("__ast_clone__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
            }
            AstNodeKind::MacroCall => {
                self.codegen.emit(Instruction::VecNew(0));
                for call_arg in &node.call_args {
                    self.gen_materialize_frozen_ast_arg(&call_arg.value)?;
                    self.codegen.emit(Instruction::ListAppend);
                }
                let callee = node
                    .slot_a
                    .as_ref()
                    .ok_or_else(|| RuntimeError::msg("macro call AST missing callee"))?;
                self.codegen
                    .emit(Instruction::Push(Value::RuntimeAst(Arc::new(
                        (**callee).clone(),
                    ))));
                self.codegen
                    .emit(Instruction::Load("__ast_macro_call__".into()));
                self.codegen.emit(Instruction::Call { argc: 2 });
            }
            _ => {
                self.codegen
                    .emit(Instruction::Push(Value::RuntimeAst(Arc::new(node.clone()))));
            }
        }
        Ok(())
    }

    /// 压入一个宏调用实参。调用点为解析期冻结 AST；宏体内物化以使宏参数与嵌套 `{...}` 正确解析。
    fn gen_push_macro_call_arg(&mut self, arg: &MacroCallArg) -> Result<()> {
        if arg.is_splat {
            if arg.node.kind != crate::runtime_ast::AstNodeKind::VarRef {
                return Err(RuntimeError::type_err(
                    "macro splat argument must be a simple identifier",
                ));
            }
            self.codegen.emit(Instruction::Load(arg.node.text.clone()));
            self.codegen.emit(Instruction::Load("__ast_clone__".into()));
            self.codegen.emit(Instruction::Call { argc: 1 });
        } else if self.macro_depth > 0 {
            self.gen_materialize_frozen_ast_arg(&arg.node)?;
        } else {
            self.codegen
                .emit(Instruction::Push(Value::RuntimeAst(arg.node.clone())));
        }
        Ok(())
    }

    /// 压入表达式的编译期冻结 AST（宏被调名、quote 体等）。
    fn gen_frozen_ast_expr(&mut self, expr: &Expr) {
        let ast = runtime_ast::ast_from_expr(expr);
        self.codegen
            .emit(Instruction::Push(Value::RuntimeAst(Arc::new(ast))));
    }

    /// 宏体内，宏调用实参中的裸标识符在运行时指向宏参数。
    fn gen_materialized_ast_expr(&mut self, expr: &Expr) -> Result<()> {
        if self.macro_depth > 0 {
            if let ExprKind::Var(name) = &expr.kind {
                self.codegen.emit(Instruction::Load(name.clone()));
                self.codegen.emit(Instruction::Load("__ast_clone__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                return Ok(());
            }
        }
        self.gen_frozen_ast_expr(expr);
        Ok(())
    }

    fn gen_expr(&mut self, expr: &Expr) -> Result<()> {
        self.codegen.set_loc(expr.loc.line, expr.loc.column);
        let direct_const_call = match &expr.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Var(name) if self.const_context.is_const_function(name) => {
                    Some(name.as_str())
                }
                _ => None,
            },
            _ => None,
        };
        let foldable_shape = !matches!(
            expr.kind,
            ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Bool(_)
                | ExprKind::None
                | ExprKind::Bytes(_)
                | ExprKind::List(_)
                | ExprKind::Dict(_)
                | ExprKind::Set(_)
        );
        match foldable_shape
            .then(|| self.const_context.try_eval(expr))
            .transpose()
            .map(|result| result.flatten())
        {
            Ok(Some(value))
                if !value_contains_frozen(&value)
                    || direct_const_call.is_some()
                    || matches!(&expr.kind, ExprKind::Var(name) if self.const_context.value(name).is_some())
                    || matches!(&expr.kind, ExprKind::Member { object, .. } if matches!(&object.kind, ExprKind::Var(name) if self.const_context.is_module(name))) =>
            {
                self.codegen.emit(Instruction::Push(value));
                return Ok(());
            }
            Ok(Some(_)) => {}
            Err(error) if direct_const_call.is_some() => return Err(error),
            // Opportunistic constant folding must not turn a runtime error into a
            // compile error (notably inside try/catch).
            Err(_) | Ok(None) => {}
        }
        if let Some(name) = direct_const_call {
            return Err(RuntimeError::msg(format!(
                "const func `{name}` requires compile-time arguments"
            )));
        }
        match &expr.kind {
            ExprKind::Number(n) => {
                match crate::value::number_literal(n)? {
                    Value::Num(Num::Small(value)) => {
                        self.codegen.emit(Instruction::PushSmall(value))
                    }
                    value => self.codegen.emit(Instruction::Push(value)),
                };
            }
            ExprKind::String(s) => {
                self.codegen.emit(Instruction::Push(Value::Text(s.clone())));
            }
            ExprKind::FString(parts) => {
                self.gen_fstring(parts)?;
            }
            ExprKind::Bool(b) => {
                self.codegen.emit(Instruction::Push(Value::Bool(*b)));
            }
            ExprKind::None => {
                self.codegen.emit(Instruction::Push(Value::None));
            }
            ExprKind::Var(name) => {
                self.emit_load_name(name);
            }
            ExprKind::Placeholder => {
                return Err(RuntimeError::msg(
                    "internal error: unresolved '_' (expected fill at parse time)",
                ));
            }
            ExprKind::Unary { op, operand } => {
                self.gen_expr(operand)?;
                match op {
                    UnaryOp::Neg => {
                        self.codegen.emit(Instruction::Neg);
                    }
                    UnaryOp::Not => {
                        self.codegen.emit(Instruction::Not);
                    }
                    UnaryOp::TruthyNot => {
                        self.codegen.emit(Instruction::TruthyNot);
                    }
                    UnaryOp::Invert => {
                        self.codegen.emit(Instruction::Invert);
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                match op {
                    BinaryOp::And => {
                        let end = self.codegen.fresh_label();
                        let rest = self.codegen.fresh_label();
                        let temp = self.codegen.fresh_temp("__sc_and");
                        self.gen_expr(left)?;
                        self.emit_store_temp(&temp);
                        self.emit_load_temp(&temp);
                        self.codegen.emit(Instruction::GotoIfNot(end));
                        self.gen_expr(right)?;
                        self.codegen.emit(Instruction::Goto(rest));
                        self.codegen.mark_label(end);
                        self.emit_load_temp(&temp);
                        self.codegen.mark_label(rest);
                    }
                    BinaryOp::Or => {
                        let use_left = self.codegen.fresh_label();
                        let end = self.codegen.fresh_label();
                        let temp = self.codegen.fresh_temp("__sc_or");
                        self.gen_expr(left)?;
                        self.emit_store_temp(&temp);
                        self.emit_load_temp(&temp);
                        self.codegen.emit(Instruction::GotoIf(use_left));
                        self.gen_expr(right)?;
                        self.codegen.emit(Instruction::Goto(end));
                        self.codegen.mark_label(use_left);
                        self.emit_load_temp(&temp);
                        self.codegen.mark_label(end);
                    }
                    _ => {
                        self.gen_expr(left)?;
                        self.gen_expr(right)?;
                        let instr = match op {
                            BinaryOp::Add => Instruction::Add,
                            BinaryOp::Sub => Instruction::Sub,
                            BinaryOp::Mul => Instruction::Mul,
                            BinaryOp::Div => Instruction::Div,
                            BinaryOp::Mod => Instruction::Mod,
                            BinaryOp::Pow => Instruction::Pow,
                            BinaryOp::BitAnd => Instruction::BitAnd,
                            BinaryOp::BitOr => Instruction::BitOr,
                            BinaryOp::BitXor => Instruction::BitXor,
                            BinaryOp::LShift => Instruction::LShift,
                            BinaryOp::RShift => Instruction::RShift,
                            BinaryOp::Eq => Instruction::Eq,
                            BinaryOp::Ne => Instruction::Ne,
                            BinaryOp::Lt => Instruction::Lt,
                            BinaryOp::Le => Instruction::Le,
                            BinaryOp::Gt => Instruction::Gt,
                            BinaryOp::Ge => Instruction::Ge,
                            BinaryOp::In => Instruction::In,
                            BinaryOp::Is => Instruction::Is,
                            BinaryOp::IsNot => Instruction::IsNot,
                            // And/Or 应在短路 lowering 阶段被消除；到达此处属内部错误。
                            BinaryOp::And | BinaryOp::Or => {
                                return Err(RuntimeError::msg(
                                    "internal: And/Or must be lowered to short-circuit before codegen (theoretically unreachable)",
                                ));
                            }
                        };
                        self.codegen.emit(instr);
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                let has_named = args.iter().any(|a| a.name.is_some());
                let has_kwsplat = args.iter().any(|a| a.is_kwsplat);
                let has_splat = args.iter().any(|a| a.is_splat);
                if has_named || has_kwsplat {
                    self.gen_call_args_and_kwargs(args)?;
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::CallEx);
                } else if has_splat {
                    self.codegen.emit(Instruction::VecNew(0));
                    for a in args {
                        if a.is_splat {
                            self.gen_expr(&a.value)?;
                            self.codegen.emit(Instruction::ListExtend);
                        } else {
                            self.gen_expr(&a.value)?;
                            self.codegen.emit(Instruction::ListAppend);
                        }
                    }
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::CallList);
                } else if self.try_emit_generic_call(callee, args)? {
                } else if self.is_self_call(callee) && !self.current_func_has_flexible_params() {
                    for a in args {
                        self.gen_expr(&a.value)?;
                    }
                    self.codegen
                        .emit(Instruction::CallSelf { argc: args.len() });
                } else {
                    for a in args {
                        self.gen_expr(&a.value)?;
                    }
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::Call { argc: args.len() });
                }
            }
            ExprKind::Member { object, field } => {
                self.gen_expr(object)?;
                self.codegen.emit(Instruction::GetAttr(field.clone()));
            }
            ExprKind::Index { object, index } => {
                if let ExprKind::Var(name) = &object.kind {
                    if self.program.generic_functions.contains_key(name) {
                        let type_args = monomorph::type_args_from_index_expr(index)
                            .map_err(RuntimeError::msg)?;
                        let func = self.instantiate_generic(name, type_args)?;
                        self.codegen.emit(Instruction::Push(Value::Function(func)));
                        self.codegen.emit(Instruction::ResolveFuncTypes);
                        return Ok(());
                    }
                }
                self.gen_expr(object)?;
                if self.expr_is_generic_type_formable(object) {
                    self.gen_type_index_operand(index)?;
                } else {
                    self.gen_expr(index)?;
                }
                self.codegen.emit(Instruction::Index);
            }
            ExprKind::List(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::VecNew(elems.len()));
            }
            ExprKind::ListComp {
                elem,
                items,
                guards,
            } => {
                self.gen_list_comp(elem, items, guards)?;
            }
            ExprKind::SetComp {
                elem,
                items,
                guards,
            } => {
                self.gen_set_comp(elem, items, guards)?;
            }
            ExprKind::DictComp {
                key,
                value,
                items,
                guards,
            } => {
                self.gen_dict_comp(key, value, items, guards)?;
            }
            ExprKind::GeneratorExp {
                elem,
                items,
                guards,
            } => {
                self.gen_generator_exp(elem, items, guards)?;
            }
            ExprKind::Dict(entries) => {
                for (k, v) in entries {
                    self.gen_expr(k)?;
                    self.gen_expr(v)?;
                }
                self.codegen.emit(Instruction::DictNew(entries.len()));
            }
            ExprKind::Set(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::SetNew(elems.len()));
            }
            ExprKind::Tuple(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::TupleNew(elems.len()));
            }
            ExprKind::Bytes(bytes) => {
                self.codegen
                    .emit(Instruction::Push(Value::Bytes(Arc::new(bytes.clone()))));
            }
            ExprKind::DoFunc {
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
            } => {
                let free_all = free_vars::free_vars_with_return_wrapper(
                    params,
                    body,
                    return_wrapper.as_deref(),
                );
                // 只捕获词法局部；模块级名字留在函数内用 LoadGlobal / module_env。
                let free: Vec<String> = free_all
                    .into_iter()
                    .filter(|n| self.is_enclosing_local(n))
                    .collect();
                let captured: HashSet<String> = free.iter().cloned().collect();
                let is_generator = crate::ast::block_has_yield(body);
                let func = self.compile_function(
                    "<do>",
                    params,
                    body,
                    CompileFnExtras {
                        return_type: return_type.as_deref(),
                        return_strong: *return_strong,
                        return_wrapper: return_wrapper.as_ref().map(|b| *b.clone()),
                        captured_names: captured,
                        is_generator,
                        display_name: None,
                    },
                )?;
                self.emit_function_value_with_defaults(params, func)?;
                if !free.is_empty() {
                    for name in &free {
                        self.codegen
                            .emit(Instruction::Push(Value::Text(name.clone())));
                        self.emit_load_name(name);
                    }
                    self.codegen.emit(Instruction::DictNew(free.len()));
                    self.codegen
                        .emit(Instruction::Load("__make_closure__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                }
            }
            ExprKind::Pipeline {
                left,
                right,
                pipe_name,
            } => {
                self.gen_expr(left)?;
                self.emit_store_temp(pipe_name);
                self.gen_expr(right)?;
            }
            ExprKind::Slice {
                object,
                start,
                end,
                step,
            } => {
                self.gen_expr(object)?;
                self.gen_slice_bound(start.as_deref())?;
                self.gen_slice_bound(end.as_deref())?;
                self.gen_slice_bound(step.as_deref())?;
                self.codegen.emit(Instruction::SliceGet);
            }
            ExprKind::TypeConvert { type_expr, value } => {
                if self.macro_depth > 0 {
                    self.gen_materialized_ast_expr(value)?;
                    self.gen_materialized_ast_expr(type_expr)?;
                    self.codegen
                        .emit(Instruction::Load("__ast_type_convert__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                } else {
                    // 类型侧按普通表达式求值（getattr），不拼点分 TypeRef 路径。
                    self.gen_expr(type_expr)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::Load("convert".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                }
            }
            ExprKind::MacroCall { callee, args } => {
                if self.macro_depth > 0 {
                    // 宏体内嵌套宏调用只组合 AST，此处不展开。
                    self.codegen.emit(Instruction::VecNew(0));
                    for arg in args {
                        self.gen_push_macro_call_arg(arg)?;
                        self.codegen.emit(Instruction::ListAppend);
                    }
                    self.gen_frozen_ast_expr(callee);
                    self.codegen
                        .emit(Instruction::Load("__ast_macro_call__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                } else {
                    for arg in args {
                        self.gen_push_macro_call_arg(arg)?;
                    }
                    self.gen_macro_callee(callee)?;
                    self.codegen
                        .emit(Instruction::MacroCall { argc: args.len() });
                }
            }
            ExprKind::Quote {
                hygienic_names,
                bindings,
                body,
            } => {
                let mut hyg_vals = Vec::new();
                for name in hygienic_names {
                    hyg_vals.push(Value::Text(name.clone()));
                }
                self.codegen
                    .emit(Instruction::Push(Value::List(Shared::new(hyg_vals))));
                let mut bind_vals = Vec::new();
                for binding in bindings {
                    let ast = runtime_ast::ast_from_expr(binding);
                    bind_vals.push(Value::RuntimeAst(Arc::new(ast)));
                }
                self.codegen
                    .emit(Instruction::Push(Value::List(Shared::new(bind_vals))));
                let body_ast = runtime_ast::ast_from_block(body);
                self.codegen
                    .emit(Instruction::Push(Value::RuntimeAst(Arc::new(body_ast))));
                self.codegen.emit(Instruction::Load("quote".into()));
                self.codegen.emit(Instruction::Call { argc: 3 });
            }
            ExprKind::IfThenElse {
                cond,
                then_expr,
                else_expr,
            } => {
                let else_label = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                self.gen_expr(cond)?;
                self.codegen.emit(Instruction::GotoIfNot(else_label));
                self.gen_expr(then_expr)?;
                self.codegen.emit(Instruction::Goto(end));
                self.codegen.mark_label(else_label);
                self.gen_expr(else_expr)?;
                self.codegen.mark_label(end);
            }
            ExprKind::Handle { operand } => {
                let catch_label = self.codegen.fresh_label();
                let end_label = self.codegen.fresh_label();
                self.codegen.emit(Instruction::EnterTry {
                    catch_label,
                    else_label: 0,
                    end_label,
                });
                // 与 try 一样入栈，使 loop 内 break/continue 能补发 PopTry。
                self.handler_stack.push(OpenHandler::Try);
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::Goto(end_label));
                self.codegen.mark_label(catch_label);
                self.codegen.emit(Instruction::Push(Value::None));
                self.codegen.mark_label(end_label);
                self.handler_stack.pop();
                self.codegen.emit(Instruction::PopTry);
            }
            ExprKind::Go { operand } => {
                self.gen_go_operand(operand)?;
            }
            ExprKind::ParFor { items, body } => {
                self.gen_par_for(items, body)?;
            }
            ExprKind::ParBlock { exprs } => {
                self.gen_par_block(exprs)?;
            }
            ExprKind::Snap { operand } => {
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::Snap);
            }
            ExprKind::TryPropagate { operand } => {
                if self.current_func.is_none() || self.yielding {
                    return Err(RuntimeError::msg(
                        "? is only valid inside a non-generator function",
                    ));
                }
                let success = self.codegen.fresh_label();
                let value = self.codegen.fresh_temp("__try_value");
                self.gen_expr(operand)?;
                self.emit_store_temp(&value);
                self.emit_load_temp(&value);
                self.codegen
                    .emit(Instruction::Load("__try_failed__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.codegen.emit(Instruction::GotoIfNot(success));
                self.emit_load_temp(&value);
                self.gen_return_from_tos()?;
                self.codegen.mark_label(success);
                self.emit_load_temp(&value);
                self.codegen
                    .emit(Instruction::Load("__try_unwrap__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
            }
            ExprKind::Await { operand } => {
                if matches!(operand.kind, ExprKind::Call { .. }) {
                    self.gen_go_operand(operand)?;
                } else {
                    self.gen_expr(operand)?;
                }
                self.codegen.emit(Instruction::Await);
            }
            ExprKind::Suspend => {
                self.emit_suspend_expr();
            }
            ExprKind::Select { cases, else_block } => {
                self.gen_select(cases, else_block.as_ref())?;
            }
            ExprKind::NamedAssign { name, value } => {
                self.gen_expr(value)?;
                self.emit_bind_name(name);
                self.emit_load_name(name);
            }
            ExprKind::Match {
                subject,
                cases,
                else_block,
            } => {
                let end = self.codegen.fresh_label();
                self.match_expr_ends.push(end);
                self.gen_match(subject, cases, else_block.as_ref(), true)?;
                self.match_expr_ends.pop();
                self.codegen.mark_label(end);
            }
        }
        Ok(())
    }

    fn gen_go_operand(&mut self, operand: &Expr) -> Result<()> {
        if let ExprKind::Call { callee, args } = &operand.kind {
            let has_named = args.iter().any(|a| a.name.is_some());
            let has_kwsplat = args.iter().any(|a| a.is_kwsplat);
            let has_splat = args.iter().any(|a| a.is_splat);
            if !has_named && !has_kwsplat && !has_splat {
                for a in args {
                    self.gen_expr(&a.value)?;
                }
                self.gen_expr(callee)?;
                self.codegen.emit(Instruction::GoCall(args.len()));
                return Ok(());
            }
            self.gen_call_args_and_kwargs(args)?;
            self.gen_expr(callee)?;
            self.codegen.emit(Instruction::GoCallEx);
            return Ok(());
        }
        // 非调用：求值后包装为已完成 Task。
        self.gen_expr(operand)?;
        self.codegen.emit(Instruction::GoValue);
        Ok(())
    }

    /// `par for (x in xs) { body }` → `std.async.par_map(xs, do(x) { body })`
    /// 多个迭代器时先 `__zip_iter__`，再在回调里按元组下标解包。
    fn gen_par_for(&mut self, items: &[ForItem], body: &Block) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err(
                "par for requires at least one iterator",
            ));
        }
        let bound: HashSet<String> = items.iter().flat_map(ForItem::bound_names).collect();
        Self::check_par_no_shared_assign(body, &bound)?;

        let loc = items[0].iterable.loc;
        let (iterable, params, do_body) = if items.len() == 1 {
            let params = vec![FuncParam {
                name: items[0].name.clone(),
                pattern: items[0].pattern.clone(),
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            }];
            (items[0].iterable.clone(), params, body.clone())
        } else {
            let zip_args: Vec<CallArg> = items
                .iter()
                .map(|item| CallArg {
                    name: None,
                    is_splat: false,
                    is_kwsplat: false,
                    value: item.iterable.clone(),
                })
                .collect();
            let iterable = Expr::new(
                loc,
                ExprKind::Call {
                    callee: Box::new(Expr::new(loc, ExprKind::Var("__zip_iter__".into()))),
                    args: zip_args,
                },
            );
            let zip_name = "__par_zip".to_string();
            let mut prefix = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if item.name == "_" {
                    continue;
                }
                let init = Expr::new(
                    loc,
                    ExprKind::Index {
                        object: Box::new(Expr::new(loc, ExprKind::Var(zip_name.clone()))),
                        index: Box::new(Expr::new(loc, ExprKind::Number(i.to_string()))),
                    },
                );
                prefix.push(LocatedStmt {
                    line: loc.line,
                    column: loc.column,
                    stmt: if let Some(pattern) = &item.pattern {
                        Stmt::DestructDecl {
                            visibility: Visibility::Default,
                            is_const: false,
                            is_var: false,
                            pattern: pattern.clone(),
                            init,
                        }
                    } else {
                        Stmt::VarDecl {
                            visibility: Visibility::Default,
                            is_const: false,
                            is_var: false,
                            name: item.name.clone(),
                            type_expr: None,
                            type_strong: false,
                            init: Some(init),
                        }
                    },
                });
            }
            prefix.extend(body.iter().cloned());
            let params = vec![FuncParam {
                name: zip_name,
                pattern: None,
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            }];
            (iterable, params, prefix)
        };
        let do_fn = Expr::new(
            loc,
            ExprKind::DoFunc {
                params,
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                body: do_body,
            },
        );
        let call = Self::make_std_async_call(loc, "par_map", vec![iterable, do_fn]);
        self.gen_expr(&call)
    }

    /// `par { e1; e2 }` → `std.async.gather([go e1, go e2, ...])`
    fn gen_par_block(&mut self, exprs: &[Expr]) -> Result<()> {
        if exprs.is_empty() {
            return Err(RuntimeError::type_err(
                "par block requires at least one expression",
            ));
        }
        let empty = HashSet::new();
        for e in exprs {
            // 把单表达式包成块检查赋值（`par { x = 1 }` 非法跨任务写）
            let stub = vec![LocatedStmt {
                line: e.loc.line,
                column: e.loc.column,
                stmt: Stmt::Expr(e.clone()),
            }];
            Self::check_par_no_shared_assign(&stub, &empty)?;
        }
        let loc = exprs[0].loc;
        let go_elems: Vec<Expr> = exprs
            .iter()
            .map(|e| {
                Expr::new(
                    e.loc,
                    ExprKind::Go {
                        operand: Box::new(e.clone()),
                    },
                )
            })
            .collect();
        let list = Expr::new(loc, ExprKind::List(go_elems));
        let call = Self::make_std_async_call(loc, "gather", vec![list]);
        self.gen_expr(&call)
    }

    fn make_std_async_call(loc: SourceLoc, name: &str, args: Vec<Expr>) -> Expr {
        let std_async = Expr::new(
            loc,
            ExprKind::Member {
                object: Box::new(Expr::new(
                    loc,
                    ExprKind::Member {
                        object: Box::new(Expr::new(loc, ExprKind::Var("std".into()))),
                        field: "async".into(),
                    },
                )),
                field: name.into(),
            },
        );
        Expr::new(
            loc,
            ExprKind::Call {
                callee: Box::new(std_async),
                args: args
                    .into_iter()
                    .map(|value| CallArg {
                        name: None,
                        is_splat: false,
                        is_kwsplat: false,
                        value,
                    })
                    .collect(),
            },
        )
    }

    /// 禁止 `par` 体对封闭作用域名字赋值（裸共享可变）。
    fn check_par_no_shared_assign(body: &Block, bound: &HashSet<String>) -> Result<()> {
        let mut assigned = HashSet::new();
        collect_assigned_names(body, &mut assigned);
        let free: HashSet<String> = free_vars::free_vars_in_block(body, bound)
            .into_iter()
            .collect();
        if let Some(name) = assigned.intersection(&free).next() {
            return Err(RuntimeError::msg(format!(
                "cannot assign to '{name}' across par/go tasks; use Mutex / Channel / Atomic"
            )));
        }
        Ok(())
    }

    fn gen_select(&mut self, cases: &[SelectCase], else_block: Option<&Block>) -> Result<()> {
        let end = self.codegen.fresh_label();
        let start = self.codegen.fresh_label();
        let idx_tmp = self.codegen.fresh_temp("__sel_idx");

        // 预处理 sleep 截止时间。
        let mut sleep_temps: Vec<Option<String>> = Vec::with_capacity(cases.len());
        for case in cases {
            if let Some(secs) = select_sleep_seconds_expr(&case.event) {
                let tmp = self.codegen.fresh_temp("__sel_deadline");
                self.gen_expr(secs)?;
                self.codegen.emit(Instruction::MakeDeadline);
                self.emit_store_temp(&tmp);
                sleep_temps.push(Some(tmp));
            } else {
                sleep_temps.push(None);
            }
        }

        // 每轮打乱 case 次序再 poll（多就绪公平）。
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::SelectBegin(cases.len()));
        let attempt = self.codegen.fresh_label();
        self.codegen.mark_label(attempt);
        self.codegen.emit(Instruction::SelectNextIndex);
        self.emit_store_temp(&idx_tmp);
        self.emit_load_temp(&idx_tmp);
        self.codegen
            .emit(Instruction::Push(Value::Num(Num::Small(-1))));
        self.codegen.emit(Instruction::Eq);
        let have_case = self.codegen.fresh_label();
        self.codegen.emit(Instruction::GotoIfNot(have_case));

        // 本轮次序已耗尽且无一就绪。
        if let Some(else_b) = else_block {
            self.emit_select_idle(&sleep_temps);
            // 再公平 poll 一轮；仍无则 else
            self.codegen.emit(Instruction::SelectBegin(cases.len()));
            let attempt2 = self.codegen.fresh_label();
            self.codegen.mark_label(attempt2);
            self.codegen.emit(Instruction::SelectNextIndex);
            self.emit_store_temp(&idx_tmp);
            self.emit_load_temp(&idx_tmp);
            self.codegen
                .emit(Instruction::Push(Value::Num(Num::Small(-1))));
            self.codegen.emit(Instruction::Eq);
            let have_case2 = self.codegen.fresh_label();
            self.codegen.emit(Instruction::GotoIfNot(have_case2));
            self.gen_block(else_b, true)?;
            self.codegen.emit(Instruction::Goto(end));
            self.codegen.mark_label(have_case2);
            self.gen_select_dispatch_cases(cases, &sleep_temps, &idx_tmp, attempt2, end)?;
        } else {
            self.emit_select_idle(&sleep_temps);
            self.codegen.emit(Instruction::Goto(start));
        }

        self.codegen.mark_label(have_case);
        self.gen_select_dispatch_cases(cases, &sleep_temps, &idx_tmp, attempt, end)?;
        self.codegen.mark_label(end);
        Ok(())
    }

    /// 按 `idx_tmp` 中的 case 下标 poll；未就绪则跳回 `attempt`。
    fn gen_select_dispatch_cases(
        &mut self,
        cases: &[SelectCase],
        sleep_temps: &[Option<String>],
        idx_tmp: &str,
        attempt: usize,
        end: usize,
    ) -> Result<()> {
        for (i, case) in cases.iter().enumerate() {
            let next = self.codegen.fresh_label();
            self.emit_load_temp(idx_tmp);
            self.codegen
                .emit(Instruction::Push(Value::Num(Num::Small(i as i64))));
            self.codegen.emit(Instruction::Eq);
            self.codegen.emit(Instruction::GotoIfNot(next));
            self.gen_select_poll(&case.event, sleep_temps[i].as_deref())?;
            self.codegen.emit(Instruction::GotoIfNot(attempt));
            if let Some(name) = &case.bind {
                if name == "_" {
                    self.codegen.emit(Instruction::Pop);
                } else {
                    self.emit_bind_name(name);
                }
            } else {
                self.codegen.emit(Instruction::Pop);
            }
            self.gen_block(&case.body, true)?;
            self.codegen.emit(Instruction::Goto(end));
            self.codegen.mark_label(next);
        }
        self.codegen.emit(Instruction::Goto(attempt));
        Ok(())
    }

    /// 表达式位置的 `suspend`：指令本身不压值，补 `none` 满足「expr 留 1 值」契约，
    /// 供语句层 `Pop` / 表达式位消费。勿用于 select 空转让步。
    fn emit_suspend_expr(&mut self) {
        self.codegen.emit(Instruction::Suspend);
        self.codegen.emit(Instruction::Push(Value::None));
    }

    /// 控制流位置的裸挂起（select idle 等）：不压值，后继不得假定栈顶有结果。
    fn emit_suspend_idle(&mut self) {
        self.codegen.emit(Instruction::Suspend);
    }

    /// 有 sleep case 时用 SelectIdle（睡到最近截止 + 调度让出），避免 task 上 Suspend 永久挂起饿死 tick。
    /// 无 sleep 时仍 Suspend，让通道等待能调度其它 fiber。
    fn emit_select_idle(&mut self, sleep_temps: &[Option<String>]) {
        let deadlines: Vec<&String> = sleep_temps.iter().filter_map(|t| t.as_ref()).collect();
        if deadlines.is_empty() {
            self.emit_suspend_idle();
            return;
        }
        for tmp in &deadlines {
            self.emit_load_temp(tmp);
        }
        self.codegen.emit(Instruction::SelectIdle(deadlines.len()));
    }

    fn gen_select_poll(&mut self, event: &Expr, sleep_tmp: Option<&str>) -> Result<()> {
        if let Some(tmp) = sleep_tmp {
            self.emit_load_temp(tmp);
            self.codegen.emit(Instruction::SelectPollDeadline);
            return Ok(());
        }
        match &event.kind {
            ExprKind::Await { operand } => {
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::SelectPollTask);
                Ok(())
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Member { object, field } = &callee.kind {
                    if field == "recv" && args.is_empty() {
                        self.gen_expr(object)?;
                        self.codegen.emit(Instruction::SelectTryRecv);
                        return Ok(());
                    }
                    if field == "send" && args.len() == 1 {
                        self.gen_expr(object)?;
                        self.gen_expr(&args[0].value)?;
                        self.codegen.emit(Instruction::SelectTrySend);
                        return Ok(());
                    }
                }
                Err(RuntimeError::msg(
                    "select case event must be ch.recv(), ch.send(v), await t, or sleep(...)",
                ))
            }
            _ => Err(RuntimeError::msg(
                "select case event must be ch.recv(), ch.send(v), await t, or sleep(...)",
            )),
        }
    }

    fn gen_list_comp(&mut self, elem: &Expr, items: &[ForItem], guards: &[Expr]) -> Result<()> {
        self.gen_collection_comp(CompKind::List, Some(elem), None, None, items, guards)
    }

    fn gen_set_comp(&mut self, elem: &Expr, items: &[ForItem], guards: &[Expr]) -> Result<()> {
        self.gen_collection_comp(CompKind::Set, Some(elem), None, None, items, guards)
    }

    fn gen_dict_comp(
        &mut self,
        key: &Expr,
        value: &Expr,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        self.gen_collection_comp(CompKind::Dict, None, Some(key), Some(value), items, guards)
    }

    fn gen_collection_comp(
        &mut self,
        kind: CompKind,
        elem: Option<&Expr>,
        key: Option<&Expr>,
        value: Option<&Expr>,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err("comprehension requires for clause"));
        }
        let result_name = self.codegen.fresh_temp(match kind {
            CompKind::List => "__list_comp_result",
            CompKind::Set => "__set_comp_result",
            CompKind::Dict => "__dict_comp_result",
        });

        match kind {
            CompKind::List => self.codegen.emit(Instruction::VecNew(0)),
            CompKind::Set => self.codegen.emit(Instruction::SetNew(0)),
            CompKind::Dict => self.codegen.emit(Instruction::DictNew(0)),
        };
        self.emit_store_temp(&result_name);

        self.gen_for_iter_setup(items)?;
        let start = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        let next = self.codegen.fresh_label();
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::IterNext);
        self.codegen.emit(Instruction::GotoIfNot(end));
        let runtime_scope = self.current_func.is_none();
        if runtime_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        self.gen_for_iter_bind(items)?;

        for guard in guards {
            self.gen_expr(guard)?;
            self.codegen.emit(Instruction::GotoIfNot(next));
        }

        self.emit_load_temp(&result_name);
        match kind {
            CompKind::List => {
                let e = elem.ok_or_else(|| {
                    RuntimeError::msg("internal: list comprehension missing element")
                })?;
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::ListAppend);
            }
            CompKind::Set => {
                let e = elem.ok_or_else(|| {
                    RuntimeError::msg("internal: set comprehension missing element")
                })?;
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::SetAdd);
            }
            CompKind::Dict => {
                let k = key
                    .ok_or_else(|| RuntimeError::msg("internal: dict comprehension missing key"))?;
                let v = value.ok_or_else(|| {
                    RuntimeError::msg("internal: dict comprehension missing value")
                })?;
                self.gen_expr(k)?;
                self.gen_expr(v)?;
                self.codegen.emit(Instruction::DictSet);
            }
        }
        // ListAppend/SetAdd/DictSet mutate the shared result container in place.
        // Their stack result is the same binding already held in `result_name`;
        // storing it again on every iteration only adds a name/slot write.
        self.codegen.emit(Instruction::Pop);
        self.codegen.mark_label(next);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
            self.block_shadows.pop();
            self.block_depth -= 1;
        }
        self.codegen.emit(Instruction::Goto(start));
        self.codegen.mark_label(end);
        self.codegen.emit(Instruction::IterEnd);
        self.emit_load_temp(&result_name);
        Ok(())
    }

    fn gen_generator_exp(&mut self, elem: &Expr, items: &[ForItem], guards: &[Expr]) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err(
                "generator expression requires for clause",
            ));
        }

        // 源可迭代对象（多路时 zip）。
        if items.len() == 1 {
            self.gen_expr(&items[0].iterable)?;
        } else {
            for item in items {
                self.gen_expr(&item.iterable)?;
            }
            self.codegen.emit(Instruction::Load("__zip_iter__".into()));
            self.codegen.emit(Instruction::Call { argc: items.len() });
        }

        let params: Vec<FuncParam> = items
            .iter()
            .map(|it| FuncParam {
                name: it.name.clone(),
                pattern: it.pattern.clone(),
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            })
            .collect();
        let param_names: HashSet<String> = params.iter().flat_map(FuncParam::bound_names).collect();

        // 只捕获词法局部；模块级名字在内层用 LoadGlobal / module_env。
        let elem_free: Vec<String> = free_vars::free_vars_in_expr(elem, &param_names)
            .into_iter()
            .filter(|n| self.is_enclosing_local(n))
            .collect();
        let elem_body = vec![LocatedStmt {
            line: 0,
            column: 1,
            stmt: Stmt::Return(Some(elem.clone())),
        }];
        let elem_fn = self.compile_function(
            "<genexpr>",
            &params,
            &elem_body,
            CompileFnExtras {
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                captured_names: elem_free.iter().cloned().collect(),
                is_generator: false,
                display_name: None,
            },
        )?;
        self.codegen
            .emit(Instruction::Push(Value::Function(Arc::new(elem_fn))));
        if !elem_free.is_empty() {
            for name in &elem_free {
                self.codegen
                    .emit(Instruction::Push(Value::Text(name.clone())));
                self.emit_load_name(name);
            }
            self.codegen.emit(Instruction::DictNew(elem_free.len()));
            self.codegen
                .emit(Instruction::Load("__make_closure__".into()));
            self.codegen.emit(Instruction::Call { argc: 2 });
        }

        for guard in guards {
            let g_free: Vec<String> = free_vars::free_vars_in_expr(guard, &param_names)
                .into_iter()
                .filter(|n| self.is_enclosing_local(n))
                .collect();
            let g_body = vec![LocatedStmt {
                line: 0,
                column: 1,
                stmt: Stmt::Return(Some(guard.clone())),
            }];
            let g_fn = self.compile_function(
                "<genexpr_guard>",
                &params,
                &g_body,
                CompileFnExtras {
                    return_type: None,
                    return_strong: false,
                    return_wrapper: None,
                    captured_names: g_free.iter().cloned().collect(),
                    is_generator: false,
                    display_name: None,
                },
            )?;
            self.codegen
                .emit(Instruction::Push(Value::Function(Arc::new(g_fn))));
            if !g_free.is_empty() {
                for name in &g_free {
                    self.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    self.emit_load_name(name);
                }
                self.codegen.emit(Instruction::DictNew(g_free.len()));
                self.codegen
                    .emit(Instruction::Load("__make_closure__".into()));
                self.codegen.emit(Instruction::Call { argc: 2 });
            }
        }
        self.codegen.emit(Instruction::VecNew(guards.len()));

        self.codegen
            .emit(Instruction::Load("__make_genexpr__".into()));
        self.codegen.emit(Instruction::Call { argc: 3 });
        Ok(())
    }

    fn gen_for(
        &mut self,
        label: Option<&str>,
        items: &[ForItem],
        body: &Block,
        else_block: Option<&Block>,
    ) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err("for requires at least one iterator"));
        }
        self.gen_for_iter_setup(items)?;
        let start = self.codegen.fresh_label();
        let continue_cleanup = self.codegen.fresh_label();
        let break_cleanup = self.codegen.fresh_label();
        let exhausted = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::IterNext);
        self.codegen.emit(Instruction::GotoIfNot(exhausted));
        // A loop body is a fresh lexical scope on every iteration. Besides making
        // the iterator binding local, this lets immutable declarations in the body
        // be initialized again on the next iteration without becoming globals.
        let runtime_scope = self.current_func.is_none();
        if runtime_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        self.gen_for_iter_bind(items)?;
        self.loop_break_labels.push(break_cleanup);
        self.loop_continue_labels.push(continue_cleanup);
        self.loop_names.push(label.map(str::to_owned));
        self.loop_handler_depths.push(self.handler_stack.len());
        self.loop_owns_stack_counter.push(false);
        self.loop_owns_iterator.push(true);
        self.gen_block(body, false)?;
        self.loop_break_labels.pop();
        self.loop_continue_labels.pop();
        self.loop_names.pop();
        self.loop_handler_depths.pop();
        self.loop_owns_stack_counter.pop();
        self.loop_owns_iterator.pop();
        if runtime_scope {
            self.block_shadows.pop();
            self.block_depth -= 1;
        }
        self.codegen.mark_label(continue_cleanup);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::Goto(start));
        self.codegen.mark_label(break_cleanup);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::IterEnd);
        self.codegen.emit(Instruction::Goto(end));
        self.codegen.mark_label(exhausted);
        self.codegen.emit(Instruction::IterEnd);
        if let Some(else_block) = else_block {
            self.gen_block(else_block, false)?;
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    fn gen_for_iter_setup(&mut self, items: &[ForItem]) -> Result<()> {
        if items.len() == 1 {
            self.gen_expr(&items[0].iterable)?;
            self.codegen.emit(Instruction::IterNew);
            return Ok(());
        }
        for item in items {
            self.gen_expr(&item.iterable)?;
        }
        self.codegen.emit(Instruction::Load("__zip_iter__".into()));
        self.codegen.emit(Instruction::Call { argc: items.len() });
        self.codegen.emit(Instruction::IterNew);
        Ok(())
    }

    fn gen_for_iter_bind(&mut self, items: &[ForItem]) -> Result<()> {
        if items.len() == 1 {
            if let Some(pattern) = &items[0].pattern {
                self.gen_destruct_bind(pattern, true, true)?;
            } else if items[0].name == "_" {
                self.codegen.emit(Instruction::Pop);
            } else {
                self.emit_bind_name(&items[0].name);
            }
            return Ok(());
        }
        let tuple_name = self.codegen.fresh_temp("__zip_tuple");
        self.emit_store_temp(&tuple_name);
        for (i, item) in items.iter().enumerate() {
            self.emit_load_temp(&tuple_name);
            self.codegen.emit(Instruction::PushSmall(i as i64));
            self.codegen.emit(Instruction::Index);
            if let Some(pattern) = &item.pattern {
                self.gen_destruct_bind(pattern, true, true)?;
            } else if item.name == "_" {
                self.codegen.emit(Instruction::Pop);
            } else {
                self.emit_bind_name(&item.name);
            }
        }
        Ok(())
    }

    fn gen_slice_bound(&mut self, bound: Option<&Expr>) -> Result<()> {
        if let Some(expr) = bound {
            self.gen_expr(expr)?;
        } else {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        Ok(())
    }

    /// 栈顶为待解构值；绑定后栈净弹出该值。
    fn gen_destruct_bind(
        &mut self,
        pattern: &DestructPattern,
        is_const: bool,
        declaring: bool,
    ) -> Result<()> {
        match pattern {
            DestructPattern::Name(name) => {
                if declaring {
                    self.emit_bind_name_flags(name, is_const);
                } else {
                    self.emit_store_name(name);
                }
            }
            DestructPattern::Discard => {
                self.codegen.emit(Instruction::Pop);
            }
            DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
                let (before, rest, after) = split_destruct_elems(elems)?;
                if let Some(rest_elem) = rest {
                    self.codegen.emit(Instruction::UnpackRest {
                        before: before.len(),
                        after: after.len(),
                    });
                    for pat in after.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                    match rest_elem {
                        DestructElem::Rest(name) => {
                            if declaring {
                                self.emit_bind_name_flags(name, is_const);
                            } else {
                                self.emit_store_name(name);
                            }
                        }
                        DestructElem::RestDiscard => {
                            self.codegen.emit(Instruction::Pop);
                        }
                        DestructElem::Pat(_) => {
                            return Err(RuntimeError::msg("internal: rest slot is not Rest"));
                        }
                    }
                    for pat in before.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                } else {
                    let n = before.len();
                    self.codegen.emit(Instruction::UnpackExact(n));
                    for pat in before.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                }
            }
            DestructPattern::Dict { entries, rest } => {
                // Convert the source to a dictionary once. This is important for
                // user-defined __unpack__: it is an observable call and must not
                // run once per extracted key.
                self.codegen
                    .emit(Instruction::Load("__unpack_view__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                let view = self.codegen.fresh_temp("__unpack_view");
                self.emit_store_temp(&view);

                for entry in entries {
                    self.emit_load_temp(&view);
                    self.codegen
                        .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    if let Some(default) = &entry.default {
                        self.codegen
                            .emit(Instruction::Load("__unpack_optional__".into()));
                        self.codegen.emit(Instruction::Call { argc: 2 });
                        let option = self.codegen.fresh_temp("__unpack_option");
                        self.emit_store_temp(&option);
                        let use_default = self.codegen.fresh_label();
                        let have_value = self.codegen.fresh_label();
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(0));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::GotoIfNot(use_default));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::Goto(have_value));
                        self.codegen.mark_label(use_default);
                        self.gen_expr(default)?;
                        self.codegen.mark_label(have_value);
                    } else {
                        self.codegen
                            .emit(Instruction::Load("__unpack_required__".into()));
                        self.codegen.emit(Instruction::Call { argc: 2 });
                    }
                    if declaring {
                        self.emit_bind_name_flags(&entry.binding, is_const);
                    } else {
                        self.emit_store_name(&entry.binding);
                    }
                }

                if let Some(rest) = rest {
                    self.emit_load_temp(&view);
                    for entry in entries {
                        self.codegen
                            .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    }
                    self.codegen.emit(Instruction::VecNew(entries.len()));
                    self.codegen
                        .emit(Instruction::Load("__unpack_rest__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    if declaring {
                        self.emit_bind_name_flags(rest, is_const);
                    } else {
                        self.emit_store_name(rest);
                    }
                }
            }
        }
        Ok(())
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
        let mut gen = Generator::new();
        assert_eq!(gen.global_slot("first"), 0);
        gen.ensure_global_name_at(0, "second");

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
            gen,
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
