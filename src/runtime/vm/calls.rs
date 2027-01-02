//! 名称/全局槽、调用与参数绑定、magic 分派与迭代器协议入口。

use super::support::*;
use super::validate::validate_function_hot;
use super::*;

impl Vm {
    /// Capabilities that apply while executing a function from `func`'s package.
    /// Root/bundle code uses the host capabilities; installed dependencies are
    /// restricted according to the host grants even when invoked from root.
    pub(super) fn function_caps(
        &self,
        func: &crate::opcode::FunctionObject,
    ) -> crate::caps::Capabilities {
        let Some(env) = func.module_env.as_ref() else {
            return self.host_caps.clone();
        };
        if env.package_id.is_empty() || env.package_id == "__root__" {
            return self.host_caps.clone();
        }
        let Some(root) = env.package_root.as_ref() else {
            return self.host_caps.clone();
        };
        self.host_caps
            .restrict_for_dependency(root, &env.package_id)
    }

    /// Switch to a function's package capabilities, returning the caller's set.
    pub(super) fn enter_function_caps(
        &mut self,
        func: &crate::opcode::FunctionObject,
    ) -> crate::caps::Capabilities {
        let next = self.function_caps(func);
        std::mem::replace(&mut self.caps, next)
    }

    /// 将平行槽刷回 SharedMap（M:1 热 `StoreGlobal` 可延迟同步；调度其它纤程前必须刷）。
    #[inline]
    pub(super) fn flush_script_globals_to_map(&mut self) {
        self.flush_script_fast_locals();
        if self.mn_parallel || !self.script_globals_map_dirty {
            return;
        }
        for (idx, name) in self.script_global_names.iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            let Some(v) = self.script_globals.get(idx).cloned() else {
                continue;
            };
            // `del` 已移除键且槽为 none：不得 insert 把绑定「复活」。
            if matches!(v, Value::None) && !self.globals.contains_key(name.as_str()) {
                continue;
            }
            if !self.globals.set_inplace(name.as_str(), v.clone()) {
                self.globals.insert(name.clone(), v);
            }
        }
        self.script_globals_map_dirty = false;
    }

    pub(super) fn init_script_globals(&mut self, names: Vec<String>) {
        self.script_global_names = names;
        self.script_globals = self
            .script_global_names
            .iter()
            .map(|name| self.globals.get(name).unwrap_or(Value::None))
            .collect();
        self.rebuild_script_global_index();
        self.publish_script_globals();
        self.rebuild_local_fn_hot();
    }

    /// 重建「脚本全局名 → 槽位」索引；名字表变化（初始化 / 模块快照恢复）后调用。
    pub(super) fn rebuild_script_global_index(&mut self) {
        self.script_global_index.clear();
        for (idx, name) in self.script_global_names.iter().enumerate() {
            if !name.is_empty() {
                self.script_global_index.insert(name.clone(), idx);
            }
        }
    }

    pub(super) fn prepare_script_fast_frame(&mut self) {
        let n = self.script_frame_slots;
        if n == 0 {
            return;
        }
        if self.lw_slots.len() < n {
            self.lw_slots.resize(n, StackVal::Empty);
        }
        for slot in self.lw_slots.iter_mut().take(n) {
            *slot = StackVal::Empty;
        }
        self.lw_sp = n;
        self.lw_base = 0;
        self.lw_depth = 1;
        self.lw_bases_sp = 0;
        self.push_lw_base(0);
    }

    pub(super) fn script_fast_slot(&self, local: usize) -> Option<&StackVal> {
        if self.lw_bases_sp == 0 {
            return None;
        }
        let base = self.lw_bases[0];
        let idx = base + local;
        if idx < self.lw_sp {
            Some(&self.lw_slots[idx])
        } else {
            None
        }
    }

    pub(super) fn live_script_fast_local(&self, name: &str) -> Option<Value> {
        let global = *self.script_global_index.get(name)?;
        let local = self
            .script_local_to_global
            .iter()
            .find(|&&(_, g)| g == global)
            .map(|&(l, _)| l)?;
        match self.script_fast_slot(local)? {
            StackVal::Empty => None,
            other => Some(other.copy_imm().into_value()),
        }
    }

    pub(crate) fn flush_script_fast_locals(&mut self) {
        if self.script_local_to_global.is_empty() || self.lw_bases_sp == 0 {
            return;
        }
        for idx in 0..self.script_local_to_global.len() {
            let (local, global) = self.script_local_to_global[idx];
            let Some(sv) = self.script_fast_slot(local).map(StackVal::copy_imm) else {
                continue;
            };
            // 未执行的循环/分支里的脚本快局部保持 Empty：不要把未绑定名字刷成 none。
            if matches!(sv, StackVal::Empty) {
                continue;
            }
            if global >= self.script_globals.len() {
                continue;
            }
            let val = sv.into_value();
            self.script_globals[global] = val.clone();
            if let Some(name) = self.script_global_names.get(global)
                && !name.is_empty()
                && !self.globals.set_inplace(name.as_str(), val.clone())
            {
                self.globals.insert(name.clone(), val.clone());
            }
            self.sync_local_fn_hot(global, &val);
        }
    }

    pub(super) fn publish_script_globals(&self) {
        if !self.mn_parallel {
            return;
        }
        self.mn.publish_script_globals(
            self.script_global_names.clone(),
            self.script_globals.clone(),
        );
    }

    /// M:N：各 worker 的 `script_globals` 互不共享；SharedMap 才是跨线程权威源。
    pub(super) fn overlay_script_globals_from_map(&mut self) {
        for (i, name) in self.script_global_names.iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            // 主线程未逃逸快槽（含尚未赋值的 Empty）以 lw 为准，勿被 map 盖掉。
            if self.mn_primary
                && self.lw_bases_sp > 0
                && self.script_local_to_global.iter().any(|&(_, g)| g == i)
            {
                continue;
            }
            if let Some(v) = self.globals.get(name)
                && i < self.script_globals.len()
            {
                self.script_globals[i] = v;
            }
        }
    }

    pub(super) fn pull_script_globals_if_helper(&mut self) {
        if !self.mn_parallel || self.mn_primary {
            return;
        }
        let (names, vals) = self.mn.snapshot_script_globals();
        if names.is_empty() {
            return;
        }
        self.script_global_names = names;
        self.script_globals = vals;
        // 名字表来自快照，索引必须同步重建；否则 helper 的 store 查不到槽位，
        // 既不更新本地槽也不递增 global_write_seq，主线程会继续读到旧值并重复累加。
        self.rebuild_script_global_index();
        // 发布快照可能早于 helper 上的 StoreGlobal；随后以 SharedMap 覆盖。
        self.overlay_script_globals_from_map();
        self.rebuild_local_fn_hot();
    }

    pub(super) fn localize_function(f: &FunctionObject) -> Arc<FunctionObject> {
        let mut c = f.clone();
        c.hot.ops = Arc::from(f.hot.ops.as_ref());
        c.hot.args = Arc::from(f.hot.args.as_ref());
        c.body = Arc::new((*f.body).clone());
        c.line_map = Arc::new((*f.line_map).clone());
        c.column_map = Arc::new((*f.column_map).clone());
        Arc::new(c)
    }

    pub(super) fn rebuild_local_fn_hot(&mut self) {
        self.gc.bump_jit_epoch();
        self.local_fn_hot.clear();
        self.local_fn_hot.reserve(self.script_globals.len());
        for v in &self.script_globals {
            let slot = match v {
                Value::Function(f) => Some(Self::localize_function(f)),
                Value::Cell(c) => match &*c.borrow() {
                    Value::Function(f) => Some(Self::localize_function(f)),
                    _ => None,
                },
                _ => None,
            };
            self.local_fn_hot.push(slot);
        }
    }

    pub(super) fn sync_local_fn_hot(&mut self, idx: usize, val: &Value) {
        // 任何全局写入都必须失效 LoadGlobal IC，即使函数绑定未变化。
        self.gc.bump_global_epoch();
        if self.mn_parallel && !self.mn_primary {
            self.mn.note_global_write();
        }
        if idx >= self.local_fn_hot.len() {
            return;
        }
        let new = match val {
            Value::Function(f) => Some(Self::localize_function(f)),
            Value::Cell(c) => match &*c.borrow() {
                Value::Function(f) => Some(Self::localize_function(f)),
                _ => None,
            },
            _ => None,
        };
        let changed = match (&self.local_fn_hot[idx], &new) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        self.local_fn_hot[idx] = new;
        if changed {
            self.gc.bump_jit_epoch();
        }
    }

    /// 该值是否可能改变全局函数绑定（函数或可能包裹函数的共享 Cell）。
    #[inline]
    pub(super) fn epoch_relevant_value(v: &Value) -> bool {
        matches!(v, Value::Function(_) | Value::Cell(_))
    }

    /// 按名字写入全局；若该名在 script 表中则同步槽位。
    pub(crate) fn store_global_by_name(&mut self, name: &str, val: Value) {
        let old_relevant = self
            .globals
            .get(name)
            .is_some_and(|v| Self::epoch_relevant_value(&v));
        if old_relevant || Self::epoch_relevant_value(&val) {
            self.gc.bump_jit_epoch();
        }
        if let Some(Value::Cell(cell)) = self.globals.get(name) {
            *cell.borrow_mut() = val.clone();
        } else {
            self.globals.insert(name.to_string(), val.clone());
        }
        if let Some(&script_idx) = self.script_global_index.get(name) {
            if script_idx < self.script_globals.len() {
                self.script_globals[script_idx] = val.clone();
            }
            self.sync_local_fn_hot(script_idx, &val);
        }
    }

    pub(super) fn active_module_global_env(&self) -> Option<&crate::opcode::ModuleGlobalEnv> {
        self.user_call_frames
            .iter()
            .rev()
            .find_map(|frame| frame.func.module_env.as_deref())
    }

    pub(super) fn load_script_global(&self, idx: usize) -> Result<Value> {
        let env = self.active_module_global_env();
        self.load_script_global_in(env, idx)
    }

    /// 当前活动调用帧（native 帧下标）的有效模块全局环境。
    pub(super) fn active_module_env_arc(
        &self,
    ) -> Option<std::sync::Arc<crate::opcode::ModuleGlobalEnv>> {
        self.user_call_frames
            .iter()
            .rev()
            .find_map(|frame| frame.func.module_env.clone())
    }

    /// 以显式模块环境（`None` 表示脚本顶层）解析全局下标；语义与
    /// [`Self::load_script_global`] 一致，供 JIT helper 按当前 native 帧解析。
    pub(super) fn load_script_global_in(
        &self,
        env: Option<&crate::opcode::ModuleGlobalEnv>,
        idx: usize,
    ) -> Result<Value> {
        if let Some(env) = env {
            // A finalized module owns its bindings even when the caller has a
            // parallel script slot with the same name. Flushing caller slots
            // at an eval boundary must not change lexical name resolution.
            if env.finalized
                && let Some(value) = env
                    .global_names
                    .get(idx)
                    .and_then(|name| env.globals.borrow().get(name).cloned())
            {
                return Ok(match value {
                    Value::Cell(cell) => cell.borrow().clone(),
                    value => value,
                });
            }
            if idx < self.script_globals.len()
                && env.global_names.get(idx) == self.script_global_names.get(idx)
                && let Some(v) = self.script_globals.get(idx)
                && !matches!(v, Value::None)
            {
                return Ok(match v {
                    Value::Cell(c) => c.borrow().clone(),
                    other => other.clone(),
                });
            }
            let Some(name) = env.global_names.get(idx) else {
                return Err(RuntimeError::msg(format!(
                    "internal: LoadGlobal({idx}) out of range for function global table (len {})",
                    env.global_names.len()
                )));
            };
            if name.is_empty() {
                return Err(RuntimeError::msg(format!(
                    "internal: LoadGlobal({idx}) resolves to empty global name"
                )));
            }
            // M:N helper：先读任务开始时拉下的本地槽，避免每条 LoadGlobal 抢 SharedMap。
            if let Some(&script_idx) = self.script_global_index.get(name)
                && let Some(v) = self.script_globals.get(script_idx)
                && !matches!(v, Value::None)
            {
                return Ok(match v {
                    Value::Cell(c) => c.borrow().clone(),
                    other => other.clone(),
                });
            }
            // 优先用模块快照；否则回退到活动 globals，以便 REPL 前向引用
            //（先定义 `a` 再定义 `b`）仍能解析，并使 LoadGlobal 下标绑定到
            // 函数编译期的名字，即使后来 `load_program` 替换了 `script_global_names`。
            if let Some(v) = env.globals.borrow().get(name.as_str()) {
                // 快照里可能是 NewVar 的 none，而顶层热 Store 只写了平行槽。
                if !matches!(v, Value::None) {
                    return Ok(match v {
                        Value::Cell(c) => c.borrow().clone(),
                        other => other.clone(),
                    });
                }
            }
            // 热路径平行槽优先于 NewVar 的 none / 过期快照。
            if let Some(&script_idx) = self.script_global_index.get(name)
                && let Some(v) = self.script_globals.get(script_idx)
                && !matches!(v, Value::None)
            {
                return Ok(match v {
                    Value::Cell(c) => c.borrow().clone(),
                    other => other.clone(),
                });
            }
            return match self.globals.get(name.as_str()) {
                Some(Value::Cell(c)) => Ok(c.borrow().clone()),
                Some(v) => Ok(v),
                #[cfg(feature = "python")]
                None if name == "PythonError" => {
                    exceptions::install_python(self);
                    Ok(Value::type_ref("PythonError"))
                }
                None => Err(RuntimeError::name_err(format!("undefined name: {name}"))),
            };
        }
        // 顶层：非 none 平行槽是热 Store 的权威来源；none 槽回退 SharedMap
        //（friend/`__register_dispatch__` 可能只写 map；`del` 后无键 → NameError）。
        if let Some(v) = self.script_globals.get(idx) {
            let name = self
                .script_global_names
                .get(idx)
                .map_or("", std::string::String::as_str);
            if name.is_empty() {
                return Err(RuntimeError::msg(format!(
                    "internal: LoadGlobal({idx}) resolves to empty global name"
                )));
            }
            if !matches!(v, Value::None) {
                return Ok(match v {
                    Value::Cell(c) => c.borrow().clone(),
                    other => other.clone(),
                });
            }
            return match self.globals.get(name) {
                Some(Value::Cell(c)) => Ok(c.borrow().clone()),
                Some(v) => Ok(v),
                #[cfg(feature = "python")]
                None if name == "PythonError" => {
                    exceptions::install_python(self);
                    Ok(Value::type_ref("PythonError"))
                }
                None => Err(RuntimeError::name_err(format!("undefined name: {name}"))),
            };
        }
        let Some(name) = self.script_global_names.get(idx) else {
            return Err(RuntimeError::msg(format!(
                "internal: LoadGlobal({idx}) out of range for script global table (len {})",
                self.script_global_names.len()
            )));
        };
        if name.is_empty() {
            return Err(RuntimeError::msg(format!(
                "internal: LoadGlobal({idx}) resolves to empty global name"
            )));
        }
        match self.globals.get(name.as_str()) {
            Some(Value::Cell(c)) => Ok(c.borrow().clone()),
            Some(v) => Ok(v),
            #[cfg(feature = "python")]
            None if name == "PythonError" => {
                exceptions::install_python(self);
                Ok(Value::type_ref("PythonError"))
            }
            None => Err(RuntimeError::name_err(format!("undefined name: {name}"))),
        }
    }

    /// 顶层脚本全局槽写入（无 `module_env）。同步` `script_globals` 与 `globals`。
    #[inline(always)]
    pub(super) fn store_script_global_top(&mut self, idx: usize, val: Value) -> Result<()> {
        if idx >= self.script_global_names.len() {
            return Err(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) out of range for script global table (len {})",
                self.script_global_names.len()
            )));
        }
        if self.script_global_names[idx].is_empty() {
            return Err(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) resolves to empty global name"
            )));
        }
        if self.has_const_names
            && self
                .const_names
                .contains(self.script_global_names[idx].as_str())
        {
            return Err(RuntimeError::msg(format!(
                "cannot assign to const binding: {}",
                self.script_global_names[idx]
            )));
        }
        if idx < self.script_globals.len() {
            self.script_globals[idx] = val.clone();
        }
        // 先写跨线程权威源 SharedMap，再在 `sync_local_fn_hot` 中递增 `global_write_seq`；
        // 否则主线程可能先看到序号变化并 overlay 到旧值，丢失 helper 的这次写入。
        if !self
            .globals
            .set_inplace(self.script_global_names[idx].as_str(), val.clone())
        {
            self.globals
                .insert(self.script_global_names[idx].clone(), val.clone());
        }
        self.sync_local_fn_hot(idx, &val);
        let name = self.script_global_names[idx].clone();
        self.finalize_const_init(&name);
        Ok(())
    }

    /// `StoreGlobal` 完整语义（含 `module_env）；热/冷路径共用`。
    pub(super) fn exec_store_global(&mut self, idx: usize, val: Value) -> Result<()> {
        if self.user_call_frames.is_empty() {
            return self.store_script_global_top(idx, val);
        }
        // 与 LoadGlobal 一致：有活动函数时按该函数 module_env 的名字解析下标，
        // 避免 REPL/二次 load_program 替换 script_global_names 后写错槽。
        let name = if let Some(env) = self.active_module_global_env() {
            env.global_names.get(idx).cloned().ok_or_else(|| {
                RuntimeError::msg(format!(
                    "internal: StoreGlobal({idx}) out of range for function global table (len {})",
                    env.global_names.len()
                ))
            })?
        } else {
            self.script_global_names.get(idx).cloned().ok_or_else(|| {
                RuntimeError::msg(format!(
                    "internal: StoreGlobal({idx}) out of range for script global table (len {})",
                    self.script_global_names.len()
                ))
            })?
        };
        if name.is_empty() {
            return Err(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) resolves to empty global name"
            )));
        }
        if self.const_names.contains(name.as_str()) {
            return Err(RuntimeError::msg(format!(
                "cannot assign to const binding: {name}"
            )));
        }
        // 克隆 Rc，避免与 `finalize_const_init` 的 &mut self 借权冲突。
        let module_env = self
            .user_call_frames
            .iter()
            .rev()
            .find_map(|frame| frame.func.module_env.clone());
        self.store_global_in(module_env, idx, val)
    }

    /// 函数帧内的 `StoreGlobal`（显式模块环境）；热解释路径与 JIT helper 共用。
    pub(super) fn store_global_in(
        &mut self,
        env: Option<std::sync::Arc<crate::opcode::ModuleGlobalEnv>>,
        idx: usize,
        val: Value,
    ) -> Result<()> {
        self.gc.bump_global_epoch();
        let name = if let Some(env) = &env {
            env.global_names.get(idx).cloned().ok_or_else(|| {
                RuntimeError::msg(format!(
                    "internal: StoreGlobal({idx}) out of range for function global table (len {})",
                    env.global_names.len()
                ))
            })?
        } else {
            self.script_global_names.get(idx).cloned().ok_or_else(|| {
                RuntimeError::msg(format!(
                    "internal: StoreGlobal({idx}) out of range for script global table (len {})",
                    self.script_global_names.len()
                ))
            })?
        };
        if name.is_empty() {
            return Err(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) resolves to empty global name"
            )));
        }
        if self.const_names.contains(name.as_str()) {
            return Err(RuntimeError::msg(format!(
                "cannot assign to const binding: {name}"
            )));
        }
        if let Some(env) = env {
            {
                let mut g = env.globals.borrow_mut();
                let old_relevant = g.get(name.as_str()).is_some_and(Self::epoch_relevant_value);
                if old_relevant || Self::epoch_relevant_value(&val) {
                    self.gc.bump_jit_epoch();
                }
                if let Some(Value::Cell(cell)) = g.get(name.as_str()) {
                    *cell.borrow_mut() = val.clone();
                } else {
                    g.insert(name.clone(), val.clone());
                }
            }
            if self.globals.contains_key(name.as_str())
                || self.script_global_names.iter().any(|n| n == &name)
            {
                self.store_global_by_name(&name, val);
            }
            self.finalize_const_init(&name);
        } else {
            self.store_global_by_name(&name, val);
            self.finalize_const_init(&name);
        }
        Ok(())
    }

    pub(super) fn load_script_global_by_name(&self, name: &str) -> Option<Value> {
        self.script_global_names
            .iter()
            .position(|n| n == name)
            .and_then(|idx| self.load_script_global(idx).ok())
    }

    pub(crate) fn register_enum_def(&mut self, name: String, def: Arc<crate::value::EnumDef>) {
        // EnumDef.methods 已在构建时挂好（builtin + 用户定义）。
        self.enum_defs.insert(name, def);
    }

    pub(crate) fn load_name(&self, name: &str) -> Result<Value> {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i]
                && let Some(slot) = map.get(name)
                && let Some(v) = self.locals_stack[i].get(*slot)
            {
                return Ok(match v {
                    Value::Cell(c) => c.borrow().clone(),
                    other => other.clone(),
                });
            }
        }
        // 模块函数体内的裸 Load：优先定义模块快照（use/import 绑定落于此）。
        if let Some(env) = self.active_module_global_env()
            && let Some(v) = env.globals.borrow().get(name)
        {
            return Ok(match v {
                Value::Cell(c) => c.borrow().clone(),
                other => other.clone(),
            });
        }
        // 顶层热 Store 可能只写 script_globals；非 none 槽优先。
        // none 槽回退 SharedMap（friend Dispatch 等）；无键则 NameError（含 `del`）。
        if let Some(v) = self.live_script_fast_local(name) {
            return Ok(v);
        }
        if let Some(&idx) = self.script_global_index.get(name)
            && let Some(v) = self.script_globals.get(idx)
            && !matches!(v, Value::None)
        {
            return Ok(match v {
                Value::Cell(c) => c.borrow().clone(),
                other => other.clone(),
            });
        }
        match self.globals.get(name) {
            Some(Value::Cell(c)) => Ok(c.borrow().clone()),
            Some(v) => Ok(v),
            #[cfg(feature = "python")]
            None if name == "PythonError" => {
                exceptions::install_python(self);
                Ok(Value::type_ref("PythonError"))
            }
            None => Err(RuntimeError::name_err(format!("undefined name: {name}"))),
        }
    }

    pub(crate) fn get_binding(&self, name: &str) -> Result<Value> {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i]
                && let Some(slot) = map.get(name)
                && let Some(v) = self.locals_stack[i].get(*slot)
            {
                return Ok(v.clone());
            }
        }
        self.globals
            .get(name)
            .ok_or_else(|| RuntimeError::name_err(format!("undefined name: {name}")))
    }

    pub(crate) fn upgrade_binding_to_cell(&mut self, name: &str) -> Result<Shared<Value>> {
        if let Value::Cell(cell) = self.get_binding(name)? {
            return Ok(cell);
        }
        let val = self.load_name(name)?;
        let cell = Shared::new(val);
        self.gc.track_cell(&cell);
        self.set_binding_raw(name, Value::Cell(cell.clone()));
        Ok(cell)
    }

    pub(super) fn set_binding_raw(&mut self, name: &str, val: Value) {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i]
                && let Some(slot) = map.get(name)
            {
                let slot = *slot;
                if slot >= self.locals_stack[i].len() {
                    self.locals_stack[i].resize(slot + 1, Value::None);
                }
                self.locals_stack[i][slot] = val;
                return;
            }
        }
        self.globals.insert(name.to_string(), val);
    }

    pub(crate) fn load_macro(&self, name: &str) -> Result<Value> {
        if let Some(m) = self.macros.get(name) {
            return Ok(Value::Macro(m));
        }
        if self.const_macro_names.contains(name) {
            return Err(RuntimeError::msg(format!(
                "编译期宏 `{name}` 不能在运行期调用（const macro 只在编译期展开，声明已移除）"
            )));
        }
        match self.load_name(name) {
            Ok(Value::Macro(m)) => Ok(Value::Macro(m)),
            Ok(Value::Function(_)) => Err(RuntimeError::msg(format!(
                "`{name}` 不是宏（函数使用 () 调用，宏使用 {{}} 调用）"
            ))),
            Ok(other) => Err(RuntimeError::msg(format!(
                "`{name}` 不是宏（收到 {}）",
                other.type_name()
            ))),
            Err(_) => Err(RuntimeError::msg(format!("`{name}` 不是宏"))),
        }
    }

    pub(super) fn finalize_const_init(&mut self, name: &str) {
        if self.pending_const.remove(name) {
            self.has_pending_const = !self.pending_const.is_empty();
            self.const_names.insert(name.to_string());
            self.has_const_names = true;
        }
    }

    /// 拒绝向以 `const` 绑定的槽执行 `StoreFast`（热/冷路径共用）。
    #[inline(always)]
    pub(super) fn reject_const_fast_store(&self, slot: usize) -> Result<()> {
        // Lightweight frames live in `lw_slots`; nested lexical scopes live in
        // `locals_stack` and may reuse the same numeric slot. Their const markers
        // must never reject a store aimed at the lightweight frame.
        if self.lw_depth != 0 {
            return Ok(());
        }
        if self
            .local_consts
            .last()
            .is_some_and(|state| state.const_slots.contains(&slot))
        {
            return Err(RuntimeError::msg("cannot assign to const binding"));
        }
        Ok(())
    }

    pub(super) fn store_name(&mut self, name: &str, val: Value) -> Result<()> {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i]
                && let Some(slot) = map.get(name)
            {
                let slot = *slot;
                if self.local_consts[i].const_slots.contains(&slot) {
                    return Err(RuntimeError::msg(format!(
                        "cannot assign to const binding: {name}"
                    )));
                }
                let finishes_local_const = self.local_consts[i].pending_slots.remove(&slot);
                if finishes_local_const {
                    self.local_consts[i].const_slots.insert(slot);
                }
                if let Some(Value::Cell(cell)) = self.locals_stack[i].get(slot) {
                    *cell.borrow_mut() = val;
                    return Ok(());
                }
                if slot >= self.locals_stack[i].len() {
                    self.locals_stack[i].resize(slot + 1, Value::None);
                }
                self.locals_stack[i][slot] = val;
                return Ok(());
            }
        }
        // Local bindings may shadow immutable globals. Resolve locals before
        // applying the module/global immutability guard.
        if self.const_names.contains(name) {
            return Err(RuntimeError::msg(format!(
                "cannot assign to const binding: {name}"
            )));
        }
        self.store_global_by_name(name, val);
        self.finalize_const_init(name);
        Ok(())
    }

    pub(super) fn delete_name(&mut self, name: &str) -> Result<()> {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &mut self.name_to_slot[i] {
                if let Some(&slot) = map.get(name)
                    && self.local_consts[i].const_slots.contains(&slot)
                {
                    return Err(RuntimeError::msg("cannot delete const binding"));
                }
                if let Some(slot) = map.remove(name) {
                    self.local_consts[i].pending_slots.remove(&slot);
                    if slot < self.locals_stack[i].len() {
                        self.locals_stack[i][slot] = Value::None;
                    }
                    return Ok(());
                }
            }
        }
        if self.const_names.contains(name) {
            return Err(RuntimeError::msg("cannot delete const binding"));
        }
        // BindFast 在热路径里编成 H_STORE_FAST，不会写入 name_to_slot。
        // `del` 仍按函数体里的槽位清掉局部（含轻量帧）。
        if let Some(slot) = self.fast_local_slot(name) {
            self.local_set(slot, Value::None);
            if let Some(map) = self.name_to_slot.last_mut().and_then(|m| m.as_mut()) {
                map.remove(name);
            }
            return Ok(());
        }
        if self.globals.remove(name).is_some() {
            if let Some(&idx) = self.script_global_index.get(name) {
                if idx < self.script_globals.len() {
                    self.script_globals[idx] = Value::None;
                }
                self.sync_local_fn_hot(idx, &Value::None);
            }
            return Ok(());
        }
        Err(RuntimeError::name_err(format!("name not found: {name}")))
    }

    pub(super) fn fast_local_slot(&self, name: &str) -> Option<usize> {
        let func = self.func_stack.last()?;
        for (i, p) in func.params.iter().enumerate() {
            if p.name == name {
                return Some(i);
            }
        }
        for ins in func.body.iter() {
            if let crate::opcode::Instruction::BindFast { slot, name: n, .. } = ins
                && n == name
            {
                return Some(*slot);
            }
        }
        None
    }

    pub(crate) fn struct_has_method(&self, obj: &Value, method: &str) -> bool {
        let Value::Struct(s) = obj else {
            return false;
        };
        s.def.methods.contains_key(method) || s.def.overloads.contains_key(method)
    }

    pub(crate) fn try_call_magic(
        &mut self,
        obj: &Value,
        method: &str,
        args: Vec<Value>,
    ) -> Option<Result<Value>> {
        #[cfg(feature = "python")]
        if let Value::Python(object) = obj {
            if let Err(error) = crate::runtime::python::check_access(self) {
                return Some(Err(error));
            }
            return object.magic(method, args);
        }
        if self.struct_has_method(obj, method) {
            Some(self.call_struct_method(obj, method, args))
        } else {
            type_registry::try_call_primitive_magic(self, obj, method, args)
        }
    }

    pub(super) fn magic_to_bool(&mut self, result: Result<Value>) -> Result<bool> {
        self.value_is_truthy(&result?)
    }

    pub(super) fn dispatch_binary_arith(
        &mut self,
        a: &Value,
        b: &Value,
        method: &str,
        rmethod: &str,
        fallback: impl FnOnce(&Value, &Value) -> Result<Value>,
    ) -> Result<Value> {
        if let Some(r) = self.try_call_magic(a, method, vec![b.clone()]) {
            #[cfg(feature = "python")]
            if matches!(b, Value::Python(_))
                && r.as_ref()
                    .is_err_and(|e| e.kind() == crate::ExceptionKind::UnsupportedOp)
                && let Some(result) = self.try_call_magic(b, rmethod, vec![a.clone()])
            {
                return result;
            }
            return r;
        }
        if let Some(r) = self.try_call_magic(b, rmethod, vec![a.clone()]) {
            return r;
        }
        fallback(a, b)
    }

    /// `a + b` 的完整分派（含 `__add__` / `__radd__` magic 与内建加法）。
    pub(crate) fn add_values(&mut self, a: &Value, b: &Value) -> Result<Value> {
        self.dispatch_binary_arith(a, b, "__add__", "__radd__", |x, y| x.add(y))
    }

    pub(super) fn dispatch_neg(&mut self, a: &Value) -> Result<Value> {
        if let Some(r) = self.try_call_magic(a, "__neg__", vec![]) {
            return r;
        }
        a.neg()
    }

    pub(super) fn dispatch_invert(&mut self, a: &Value) -> Result<Value> {
        if let Some(r) = self.try_call_magic(a, "__invert__", vec![]) {
            return r;
        }
        a.invert()
    }

    #[inline(never)]
    pub(crate) fn dispatch_eq(&mut self, a: &Value, b: &Value) -> Result<bool> {
        #[cfg(feature = "python")]
        if matches!(b, Value::Python(_))
            && !matches!(a, Value::Python(_))
            && !self.struct_has_method(a, "__eq__")
            && let Some(result) = self.try_call_magic(b, "__eq__", vec![a.clone()])
        {
            return self.magic_to_bool(result);
        }
        if let Some(r) = self.try_call_magic(a, "__eq__", vec![b.clone()]) {
            return self.magic_to_bool(r);
        }
        if matches!((a, b), (Value::Variant(_), Value::Variant(_))) {
            return self.dispatch_variant_eq(a, b, 0);
        }
        if let (Value::Struct(left), Value::Struct(right)) = (a, b)
            && (crate::value::is_variant_case_def(&left.def)
                || crate::value::is_variant_case_def(&right.def))
        {
            return self.dispatch_case_struct_eq(left, right, 0);
        }
        a.eq(b)
    }

    fn dispatch_case_struct_eq(
        &mut self,
        left: &std::sync::Arc<crate::value::StructInstance>,
        right: &std::sync::Arc<crate::value::StructInstance>,
        depth: usize,
    ) -> Result<bool> {
        const MAX_VARIANT_EQ_DEPTH: usize = 64;
        if depth > MAX_VARIANT_EQ_DEPTH {
            return Ok(false);
        }
        if std::sync::Arc::ptr_eq(left, right) {
            return Ok(true);
        }
        if !crate::value::is_variant_case_def(&left.def)
            || !crate::value::is_variant_case_def(&right.def)
            || !std::sync::Arc::ptr_eq(&left.def, &right.def)
        {
            return Ok(false);
        }
        if left.generic_args.len() != right.generic_args.len() {
            return Ok(false);
        }
        for (x, y) in left.generic_args.iter().zip(right.generic_args.iter()) {
            if !self.dispatch_structural_eq(x, y, depth + 1)? {
                return Ok(false);
            }
        }
        let left_slots = left.slots.borrow().clone();
        let right_slots = right.slots.borrow().clone();
        if left_slots.len() != right_slots.len() {
            return Ok(false);
        }
        for (x, y) in left_slots.iter().zip(right_slots.iter()) {
            if !self.dispatch_structural_eq(x, y, depth + 1)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn dispatch_variant_eq(&mut self, a: &Value, b: &Value, depth: usize) -> Result<bool> {
        const MAX_VARIANT_EQ_DEPTH: usize = 64;
        if depth > MAX_VARIANT_EQ_DEPTH {
            return Ok(false);
        }
        let (Value::Variant(left), Value::Variant(right)) = (a, b) else {
            return self.dispatch_structural_eq(a, b, depth);
        };
        if std::sync::Arc::ptr_eq(left, right) {
            return Ok(true);
        }
        if !std::sync::Arc::ptr_eq(&left.def, &right.def) || left.case_idx != right.case_idx {
            return Ok(false);
        }
        if left.generic_args.len() != right.generic_args.len() {
            return Ok(false);
        }
        for (x, y) in left.generic_args.iter().zip(right.generic_args.iter()) {
            if !self.dispatch_structural_eq(x, y, depth + 1)? {
                return Ok(false);
            }
        }
        self.dispatch_variant_payload_eq(&left.payload, &right.payload, depth + 1)
    }

    fn dispatch_variant_payload_eq(
        &mut self,
        left: &Value,
        right: &Value,
        depth: usize,
    ) -> Result<bool> {
        match (left, right) {
            (Value::Struct(a), Value::Struct(b)) => {
                if std::sync::Arc::ptr_eq(a, b) {
                    return Ok(true);
                }
                if !crate::value::is_variant_case_def(&a.def)
                    || !crate::value::is_variant_case_def(&b.def)
                    || !std::sync::Arc::ptr_eq(&a.def, &b.def)
                {
                    return Ok(false);
                }
                if a.generic_args.len() != b.generic_args.len() {
                    return Ok(false);
                }
                for (x, y) in a.generic_args.iter().zip(b.generic_args.iter()) {
                    if !self.dispatch_structural_eq(x, y, depth + 1)? {
                        return Ok(false);
                    }
                }
                let left_slots = a.slots.borrow().clone();
                let right_slots = b.slots.borrow().clone();
                if left_slots.len() != right_slots.len() {
                    return Ok(false);
                }
                for (x, y) in left_slots.iter().zip(right_slots.iter()) {
                    if !self.dispatch_structural_eq(x, y, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Value::Struct(_), _) | (_, Value::Struct(_)) => Ok(false),
            _ => self.dispatch_structural_eq(left, right, depth + 1),
        }
    }

    /// variant payload 内部的递归比较：容器保持结构比较，普通 struct 仍走默认身份
    /// 相等或用户 `__eq__` 重载，不会把 struct 强行改成结构相等。
    fn dispatch_structural_eq(&mut self, a: &Value, b: &Value, depth: usize) -> Result<bool> {
        const MAX_VARIANT_EQ_DEPTH: usize = 64;
        if depth > MAX_VARIANT_EQ_DEPTH {
            return Ok(false);
        }
        match (a, b) {
            (Value::Variant(_), Value::Variant(_)) => self.dispatch_variant_eq(a, b, depth),
            (Value::Struct(x), Value::Struct(y)) => {
                if std::sync::Arc::ptr_eq(x, y) {
                    return Ok(true);
                }
                if crate::value::is_variant_case_def(&x.def)
                    || crate::value::is_variant_case_def(&y.def)
                {
                    return self.dispatch_case_struct_eq(x, y, depth);
                }
                if self.struct_has_method(a, "__eq__") {
                    self.dispatch_eq(a, b)
                } else {
                    Ok(false)
                }
            }
            (Value::List(x), Value::List(y)) => {
                if Shared::ptr_eq(x, y) {
                    return Ok(true);
                }
                let left = x.borrow().clone();
                let right = y.borrow().clone();
                if left.len() != right.len() {
                    return Ok(false);
                }
                for (item_left, item_right) in left.iter().zip(right.iter()) {
                    if !self.dispatch_structural_eq(item_left, item_right, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Value::Tuple(x), Value::Tuple(y)) => {
                if std::sync::Arc::ptr_eq(x, y) {
                    return Ok(true);
                }
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (item_left, item_right) in x.iter().zip(y.iter()) {
                    if !self.dispatch_structural_eq(item_left, item_right, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Value::Dict(x), Value::Dict(y)) => {
                if Shared::ptr_eq(x, y) {
                    return Ok(true);
                }
                let left = x.borrow().clone();
                let right = y.borrow().clone();
                if left.len() != right.len() {
                    return Ok(false);
                }
                for (key, value_left) in left.iter() {
                    match right.get(key) {
                        Some(value_right)
                            if self.dispatch_structural_eq(
                                value_left,
                                value_right,
                                depth + 1,
                            )? => {}
                        _ => return Ok(false),
                    }
                }
                Ok(true)
            }
            (Value::Set(x), Value::Set(y)) => {
                if Shared::ptr_eq(x, y) {
                    return Ok(true);
                }
                let left = x.borrow();
                let right = y.borrow();
                Ok(left.len() == right.len() && left.iter().all(|key| right.contains(key)))
            }
            _ => a.eq(b),
        }
    }

    #[inline(never)]
    pub(super) fn dispatch_ne(&mut self, a: &Value, b: &Value) -> Result<bool> {
        #[cfg(feature = "python")]
        if matches!(b, Value::Python(_))
            && !matches!(a, Value::Python(_))
            && !self.struct_has_method(a, "__ne__")
            && let Some(result) = self.try_call_magic(b, "__ne__", vec![a.clone()])
        {
            return self.magic_to_bool(result);
        }
        if let Some(r) = self.try_call_magic(a, "__ne__", vec![b.clone()]) {
            return self.magic_to_bool(r);
        }
        Ok(!self.dispatch_eq(a, b)?)
    }

    #[inline(never)]
    pub(super) fn dispatch_compare(
        &mut self,
        a: &Value,
        b: &Value,
        method: &str,
        fallback: impl FnOnce(&Value, &Value) -> Result<bool>,
    ) -> Result<bool> {
        #[cfg(feature = "python")]
        if matches!(b, Value::Python(_))
            && !matches!(a, Value::Python(_))
            && !self.struct_has_method(a, method)
        {
            let reflected = match method {
                "__lt__" => "__gt__",
                "__le__" => "__ge__",
                "__gt__" => "__lt__",
                "__ge__" => "__le__",
                _ => method,
            };
            if let Some(result) = self.try_call_magic(b, reflected, vec![a.clone()]) {
                return self.magic_to_bool(result);
            }
        }
        if let Some(r) = self.try_call_magic(a, method, vec![b.clone()]) {
            return self.magic_to_bool(r);
        }
        fallback(a, b)
    }

    pub(super) fn call_struct_method(
        &mut self,
        obj: &Value,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        self.call_struct_method_with_keywords(obj, method, args, DictMap::new())
    }

    pub(super) fn call_struct_method_with_keywords(
        &mut self,
        obj: &Value,
        method: &str,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<Value> {
        let Value::Struct(s) = obj else {
            return Err(RuntimeError::msg("expected struct instance"));
        };
        if let Some(func) = s.def.methods.get(method).cloned() {
            let mut full_args = vec![obj.clone()];
            full_args.extend(args);
            return self.call_user_function_with_keywords(func, full_args, kwargs);
        }
        if let Some(overloads) = s.def.overloads.get(method).cloned() {
            let mut full_args = vec![obj.clone()];
            full_args.extend(args);
            return self.dispatch_overload_with_keywords(&overloads, &full_args, kwargs);
        }
        Err(RuntimeError::attr_err(format!(
            "{} has no method {method}",
            s.def.name
        )))
    }

    pub(crate) fn get_attr_value(&mut self, obj: &Value, field: &str) -> Result<Value> {
        get_attr(self, obj, field)
    }

    pub(crate) fn call_value(&mut self, callee: Value, args: Vec<Value>) -> Result<Value> {
        self.call_value_ex(callee, args, DictMap::new())
    }

    pub(crate) fn call_value_ex(
        &mut self,
        callee: Value,
        positional: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<Value> {
        self.user_call_deferred = false;
        let supports_keywords = matches!(&callee, Value::Function(_) | Value::GenericFunction(_))
            || matches!(&callee, Value::Builtin(b) if b.keyword_func.is_some())
            || matches!(&callee, Value::TypeRef(name) if self.struct_defs.contains_key(name)
                || type_registry::primitive_ctor_accepts_keywords(name))
            || matches!(&callee, Value::TypeSpec(spec) if self.struct_defs.contains_key(&spec.name));
        let supports_keywords = supports_keywords
            || matches!(&callee, Value::Dispatch(_))
            || (matches!(&callee, Value::Struct(_)) && self.struct_has_method(&callee, "__call__"));
        #[cfg(feature = "python")]
        let supports_keywords = supports_keywords || matches!(&callee, Value::Python(_));
        if !kwargs.is_empty() && !supports_keywords {
            return Err(RuntimeError::type_err(
                "this callable does not support keyword arguments",
            ));
        }
        let args = positional;
        match callee {
            #[cfg(feature = "python")]
            Value::Python(object) => {
                let out = object.scheduled_call(self, args.clone(), kwargs.clone())?;
                if self.block_suspend {
                    self.block_suspend = false;
                    self.arm_call_retry_with_keywords(Value::Python(object), args, kwargs);
                }
                Ok(out)
            }
            Value::Struct(ref _s) if self.struct_has_method(&callee, "__call__") => {
                self.call_struct_method_with_keywords(&callee, "__call__", args, kwargs)
            }
            Value::Builtin(b) => {
                let out = b.call_with_keywords(self, &args, &kwargs)?;
                if self.block_suspend {
                    self.block_suspend = false;
                    self.arm_call_retry_with_keywords(Value::Builtin(b), args, kwargs);
                    return Ok(Value::None);
                }
                Ok(out)
            }
            Value::Function(func) => {
                if kwargs.is_empty() && !self.debug_active {
                    match self.try_jit_heavy_call(&func, &args)? {
                        JitHeavyOutcome::Returned(value) => return Ok(value),
                        JitHeavyOutcome::Bailed => {
                            self.user_call_deferred = true;
                            return Ok(Value::None);
                        }
                        JitHeavyOutcome::NotTaken => {}
                    }
                }
                if kwargs.is_empty()
                    && !self.debug_active
                    && (func.hot_call_argc as usize) == args.len()
                {
                    self.setup_lightweight_user_call(func, args)?;
                    self.user_call_deferred = true;
                    return Ok(Value::None);
                }
                let bound = self.bind_call_arguments(&func, args, kwargs)?;
                if func.is_generator() {
                    return self.make_generator_iterator(func, bound);
                }
                self.setup_user_call(func, bound, false)?;
                self.user_call_deferred = true;
                Ok(Value::None)
            }
            Value::GenericFunction(template) => {
                let type_args =
                    infer_generic_type_args_from_values(self, &template, &args, &kwargs)?;
                let func = specialize_generic_runtime(self, &template, type_args)?;
                let bound = self.bind_call_arguments(&func, args, kwargs)?;
                if func.is_generator() {
                    return self.make_generator_iterator(func, bound);
                }
                self.setup_user_call(func, bound, false)?;
                self.user_call_deferred = true;
                Ok(Value::None)
            }
            Value::Macro(_) => Err(RuntimeError::msg(
                "macro cannot be called with (); use {} syntax",
            )),
            Value::Dispatch(table) => self.call_dispatch_with_keywords(&table, args, kwargs),
            Value::TypeRef(ref type_name) if self.struct_defs.contains_key(type_name) => {
                make_struct(self, type_name, args, None, kwargs)
            }
            Value::TypeRef(ref type_name) if self.variant_defs.contains_key(type_name) => {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err(format!(
                        "variant {type_name} expects 1 argument, got {}",
                        args.len()
                    )));
                }
                wrap_variant_payload(
                    self,
                    type_name,
                    None,
                    args.into_iter()
                        .next()
                        .expect("variant arg count checked above (theoretically unreachable)"),
                )
            }
            #[cfg(feature = "python")]
            Value::TypeRef(ref type_name) if type_name == "PythonError" => {
                exceptions::install_python(self);
                make_struct(self, type_name, args, None, kwargs)
            }
            Value::TypeRef(ref type_name) => {
                let n_args = args.len();
                if let Some(result) =
                    type_registry::call_primitive_ctor(self, type_name, args, kwargs)
                {
                    return result;
                }
                Err(RuntimeError::type_err(format!(
                    "{type_name} is not callable with {n_args} argument(s)"
                )))
            }
            Value::TypeSpec(spec) if self.variant_defs.contains_key(&spec.name) => {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err(format!(
                        "variant {} expects 1 argument, got {}",
                        spec.name,
                        args.len()
                    )));
                }
                wrap_variant_payload(
                    self,
                    &spec.name,
                    Some(spec.args.clone()),
                    args.into_iter()
                        .next()
                        .expect("variant arg count checked above (theoretically unreachable)"),
                )
            }
            Value::TypeSpec(spec) => {
                make_struct(self, &spec.name, args, Some(spec.args.clone()), kwargs)
            }
            other => Err(RuntimeError::type_err(format!(
                "value is not callable: {}",
                other.type_name()
            ))),
        }
    }

    /// 将位置参数与关键字参数绑定到函数形参槽。
    pub(super) fn bind_call_arguments(
        &mut self,
        func: &FunctionObject,
        positional: Vec<Value>,
        mut kwargs: DictMap,
    ) -> Result<Vec<Value>> {
        let n = func.params.len();
        let mut bound: Vec<Option<Value>> = (0..n).map(|_| None).collect();
        let var_i = func.variadic_param_index;
        let kwvar_i = func.kwvariadic_param_index;

        let mut ai = 0usize;
        for (pi, slot) in bound.iter_mut().enumerate() {
            if Some(pi) == var_i || Some(pi) == kwvar_i {
                break;
            }
            if ai >= positional.len() {
                break;
            }
            *slot = Some(positional[ai].clone());
            ai += 1;
        }

        if let Some(vi) = var_i {
            let rest: Vec<Value> = positional[ai..].to_vec();
            let list = Value::List(Shared::new(rest));
            self.track_value(&list);
            bound[vi] = Some(list);
        } else if ai < positional.len() {
            return Err(RuntimeError::msg(format!(
                "{}() takes {} argument(s) but {} were given",
                func.name,
                n,
                positional.len()
            )));
        }

        for (pi, param) in func.params.iter().enumerate() {
            if param.is_variadic || param.is_kwvariadic {
                continue;
            }
            let key = ValueKey::from_value(&Value::Text(param.name.clone()))?;
            if let Some(v) = kwargs.remove(&key) {
                if bound[pi].is_some() {
                    return Err(RuntimeError::msg(format!(
                        "{}() got multiple values for argument '{}'",
                        func.name, param.name
                    )));
                }
                bound[pi] = Some(v);
            }
        }

        if let Some(ki) = kwvar_i {
            let dict = Value::Dict(Shared::new(kwargs));
            self.track_value(&dict);
            bound[ki] = Some(dict);
        } else if !kwargs.is_empty() {
            let names: Vec<String> = kwargs.keys().map(value_key_to_display).collect();
            return Err(RuntimeError::msg(format!(
                "{}() got unexpected keyword argument(s): {}",
                func.name,
                names.join(", ")
            )));
        }

        for (pi, param) in func.params.iter().enumerate() {
            if bound[pi].is_some() {
                continue;
            }
            if param.is_variadic {
                let list = Value::List(Shared::new(Vec::new()));
                self.track_value(&list);
                bound[pi] = Some(list);
            } else if param.is_kwvariadic {
                let dict = Value::Dict(Shared::new(DictMap::new()));
                self.track_value(&dict);
                bound[pi] = Some(dict);
            } else if let Some(Some(d)) = func.defaults.get(pi) {
                bound[pi] = Some(d.clone());
            } else if let Some(expr) = &param.default_expr {
                let previous = self.annotation_bind_env.take();
                self.annotation_bind_env.clone_from(&func.module_env);
                let saved_caps = self.enter_function_caps(func);
                let evaluated = self.eval_expr(expr);
                self.caps = saved_caps;
                self.annotation_bind_env = previous;
                bound[pi] = Some(evaluated?);
            } else {
                return Err(RuntimeError::msg(format!(
                    "{}() missing required argument '{}'",
                    func.name, param.name
                )));
            }
        }

        bound
            .into_iter()
            .map(|v| v.ok_or_else(|| RuntimeError::msg("internal: unbound argument slot")))
            .collect()
    }

    pub(super) fn resolve_macro_args(mac: &MacroObject, args: &[Value]) -> Result<Vec<Value>> {
        if args.len() != 1 {
            return Err(RuntimeError::msg(format!(
                "宏 `{}` 必须恰好声明 1 个参数（token 串）",
                mac.name
            )));
        }
        Ok(vec![args[0].clone()])
    }

    pub(super) fn call_macro(&mut self, mac: Arc<MacroObject>, args: Vec<Value>) -> Result<Value> {
        let resolved = Self::resolve_macro_args(&mac, &args)?;
        self.flush_script_fast_locals();
        self.flush_script_globals_to_map();
        let scope = MacroEvalScope {
            bindings: self.eval_local_bindings(None),
            environment: self.eval_environment(),
        };
        self.macro_eval_scopes.push(scope);
        let result = self.call_user_function(mac.function.clone(), resolved);
        self.macro_eval_scopes.pop();
        result
    }

    pub(crate) fn value_is_truthy(&mut self, val: &Value) -> Result<bool> {
        if let Some(r) = self.try_call_magic(val, "__bool__", vec![]) {
            return match r? {
                Value::Bool(value) => Ok(value),
                value => Err(RuntimeError::type_err(format!(
                    "__bool__ must return bool, got {}",
                    value.type_name()
                ))),
            };
        }
        Ok(val.is_truthy())
    }

    pub(crate) fn value_contains(&mut self, container: &Value, item: &Value) -> Result<bool> {
        if let Some(r) = self.try_call_magic(container, "__contains__", vec![item.clone()]) {
            return r.map(|v| v.is_truthy());
        }
        match container {
            Value::List(v) => {
                for elem in v.borrow().iter() {
                    if self.dispatch_eq(elem, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Text(s) => {
                if let Value::Text(needle) = item {
                    Ok(s.contains(needle.as_str()))
                } else {
                    Ok(false)
                }
            }
            Value::Dict(d) => {
                let key = ValueKey::from_value(item)?;
                Ok(d.borrow().contains_key(&key))
            }
            Value::Set(s) => {
                let key = ValueKey::from_value(item)?;
                Ok(s.borrow().contains(&key))
            }
            Value::Tuple(t) => {
                for elem in t.iter() {
                    if self.dispatch_eq(elem, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Deque(d) => {
                let items: Vec<Value> = d.borrow().items.iter().cloned().collect();
                for elem in &items {
                    if self.dispatch_eq(elem, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Heap(h) => {
                let items = h.borrow().sorted_values();
                for elem in &items {
                    if self.dispatch_eq(elem, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Bytes(b) => match item {
                Value::Num(n) => {
                    let Some(v) = n.to_i64() else {
                        return Ok(false);
                    };
                    if !(0..=255).contains(&v) {
                        return Ok(false);
                    }
                    Ok(b.contains(&(v as u8)))
                }
                Value::Bytes(other) => Ok(crate::value::bytes_contains(b, other)),
                _ => Ok(false),
            },
            _ => {
                // 用户类型：走 `__iter__` / `__next__` 协议，不要求先物化为 list。
                let it = self.to_iterator_shared(container)?;
                while let Some(elem) = self.advance_iterator(&it)? {
                    if self.dispatch_eq(&elem, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    /// 总相等（`==`）语义的 VM 入口：供标准库逐元素去重/查找等复用，
    /// 保留用户 `__eq__` 优先级且不会对不相关类型抛 TypeError。
    pub(crate) fn values_equal(&mut self, a: &Value, b: &Value) -> Result<bool> {
        self.dispatch_eq(a, b)
    }

    /// 将任意可迭代对象转为共享 iterator 状态。
    /// 内置序列走内建游标；用户 `struct` 走 `__iter__` / `__next__` 协议。
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_iterator_shared(&mut self, v: &Value) -> Result<Shared<IteratorState>> {
        match v {
            #[cfg(feature = "python")]
            Value::Python(object) => {
                crate::runtime::python::check_access(self)?;
                let iterator = object.invoke(optive_python_abi::ITER, &[])?;
                let state = Shared::new(IteratorState {
                    kind: IteratorKind::User { obj: iterator },
                });
                self.gc.track_iter(&state);
                Ok(state)
            }
            Value::Iterator(it) => Ok(it.clone()),
            Value::Stream(_) => crate::value::value_to_iterator_shared(v),
            other => {
                if let Some(r) = self.try_call_magic(other, "__iter__", vec![]) {
                    let it_val = r?;
                    return self.iterator_from_protocol_value(it_val);
                }
                if self.struct_has_method(other, "__next__") {
                    return self.wrap_user_iterator(other.clone());
                }
                crate::value::value_to_iterator_shared(other)
            }
        }
    }

    pub(super) fn wrap_user_iterator(&mut self, obj: Value) -> Result<Shared<IteratorState>> {
        if !self.struct_has_method(&obj, "__next__") {
            return Err(RuntimeError::type_err(
                "__iter__ must return an object with __next__",
            ));
        }
        let it = Shared::new(IteratorState {
            kind: IteratorKind::User { obj },
        });
        self.gc.track_iter(&it);
        Ok(it)
    }

    pub(super) fn iterator_from_protocol_value(
        &mut self,
        it_val: Value,
    ) -> Result<Shared<IteratorState>> {
        match it_val {
            Value::Iterator(it) => Ok(it),
            Value::List(_)
            | Value::Tuple(_)
            | Value::Set(_)
            | Value::Deque(_)
            | Value::Heap(_)
            | Value::Bytes(_)
            | Value::Text(_)
            | Value::Dict(_)
            | Value::Channel(_)
            | Value::Stream(_) => Ok(Shared::new(crate::value::value_to_iterable(&it_val)?)),
            other => self.wrap_user_iterator(other),
        }
    }

    pub(crate) fn get_or_create_dispatch(&mut self, name: &str) -> Shared<DispatchTable> {
        if let Some(t) = self.globals.get(name).and_then(|v| {
            if let Value::Dispatch(t) = v {
                Some(t)
            } else {
                None
            }
        }) {
            return t;
        }
        let table = Shared::new(DispatchTable {
            name: name.to_string(),
            handlers: Shared::new(Vec::new()),
        });
        self.store_global_by_name(name, Value::Dispatch(table.clone()));
        table
    }

    pub(crate) fn get_or_create_convert(&mut self, type_name: &str) -> Shared<DispatchTable> {
        // Conversion is a very hot operation.  Looking up by the public type
        // name avoids allocating and formatting `__convert__:<type>` on every
        // successful lookup; the decorated name is only needed when a table is
        // first created (and for diagnostics).
        if let Some(table) = self.convert_tables.get(type_name) {
            return table.clone();
        }
        let table = Shared::new(DispatchTable {
            name: format!("__convert__:{type_name}"),
            handlers: Shared::new(Vec::new()),
        });
        self.convert_tables
            .insert(type_name.to_string(), table.clone());
        table
    }

    pub(super) fn call_dispatch(
        &mut self,
        table: &Shared<DispatchTable>,
        args: Vec<Value>,
    ) -> Result<Value> {
        self.call_dispatch_with_keywords(table, args, DictMap::new())
    }

    pub(super) fn call_dispatch_with_keywords(
        &mut self,
        table: &Shared<DispatchTable>,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<Value> {
        enum DispatchTarget {
            Function(Arc<FunctionObject>),
            Builtin(Arc<crate::value::BuiltinObject>),
        }

        let mut best: Option<(usize, usize, DispatchTarget)> = None;
        {
            // Keep the handler array borrowed while selecting a target and
            // clone only that target.  Previously every dispatch cloned every
            // handler, even though exactly one can be called.
            let table_ref = table.borrow();
            let handlers = table_ref.handlers.borrow();
            for (idx, handler_val) in handlers.iter().enumerate() {
                let (score, target) = match handler_val {
                    Value::Function(func) => {
                        let func = self.ensure_func_types_resolved(func.clone())?;
                        let Ok(bound) =
                            self.bind_call_arguments(&func, args.clone(), kwargs.clone())
                        else {
                            continue;
                        };
                        let Some(score) = types::dispatch_match_score(self, &func, &bound) else {
                            continue;
                        };
                        (score, DispatchTarget::Function(func))
                    }
                    Value::Builtin(b) if kwargs.is_empty() || b.keyword_func.is_some() => {
                        (usize::MAX, DispatchTarget::Builtin(b.clone()))
                    }
                    _ => continue,
                };
                match &best {
                    None => best = Some((score, idx, target)),
                    Some((best_score, best_idx, _)) => {
                        if score < *best_score || (score == *best_score && idx < *best_idx) {
                            best = Some((score, idx, target));
                        }
                    }
                }
            }
        }
        if let Some((_, _, target)) = best {
            return match target {
                DispatchTarget::Function(func) => {
                    let bound = self.bind_call_arguments(&func, args, kwargs)?;
                    if func.is_generator() {
                        return self.make_generator_iterator(func, bound);
                    }
                    self.setup_user_call(func, bound, false)?;
                    self.user_call_deferred = true;
                    Ok(Value::None)
                }
                DispatchTarget::Builtin(b) => {
                    let out = b.call_with_keywords(self, &args, &kwargs)?;
                    if self.block_suspend {
                        self.block_suspend = false;
                        self.arm_call_retry_with_keywords(Value::Builtin(b), args, kwargs);
                        return Ok(Value::None);
                    }
                    Ok(out)
                }
            };
        }
        let table_name = table.borrow().name.clone();
        if let Some(type_name) = table_name.strip_prefix("__convert__:") {
            let src = args.get(1).map_or("?", crate::value::Value::type_name);
            return Err(RuntimeError::type_err(format!(
                "no matching __convert__ handler for {type_name} from {src}"
            )));
        }
        Err(RuntimeError::type_err(format!(
            "no matching __dispatch__ for {table_name}"
        )))
    }

    pub(crate) fn convert_type(&mut self, type_expr: Value, value: Value) -> Result<Value> {
        let type_name = match &type_expr {
            Value::TypeRef(s) | Value::Text(s) => s.clone(),
            other => other.type_name_string(),
        };
        if let Some(result) = try_variant_case_convert(self, &type_name, &value) {
            return result;
        }
        let table = self.get_or_create_convert(&type_name);
        // The standard primitive conversion tables start with one fallback
        // builtin.  If no user handler has been registered, call the same
        // primitive implementation directly and avoid allocating an argument
        // vector and running the generic multimethod matcher.  As soon as a
        // custom handler exists, the normal dispatch path remains authoritative.
        let has_only_builtin_fallback = {
            let table_ref = table.borrow();
            let handlers = table_ref.handlers.borrow();
            matches!(handlers.as_slice(), [Value::Builtin(_)])
        };
        if has_only_builtin_fallback
            && let Some(result) = type_registry::call_primitive_convert(self, &type_name, &value)
        {
            return result;
        }
        let args = vec![Value::type_ref(type_name.clone()), value];
        self.call_dispatch(&table, args)
    }

    pub(super) fn value_is_truthy_fast(&mut self, val: &Value) -> Result<bool> {
        Ok(match val {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Num(n) => !n.is_zero(),
            Value::Text(s) => !s.is_empty(),
            Value::List(v) => !v.borrow().is_empty(),
            Value::Dict(d) => !d.borrow().is_empty(),
            Value::Set(s) => !s.borrow().is_empty(),
            Value::Deque(d) => !d.borrow().items.is_empty(),
            Value::Heap(h) => !h.borrow().entries.is_empty(),
            Value::Tuple(t) => !t.is_empty(),
            Value::Bytes(b) => !b.is_empty(),
            _ => return self.value_is_truthy(val),
        })
    }

    pub(crate) fn current_line(&self) -> usize {
        let line_map = self.current_line_map();
        if self.pc == 0 {
            return line_map.first().copied().unwrap_or(0);
        }
        line_map
            .get(self.pc.saturating_sub(1))
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn call_user_function_catching(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
    ) -> std::result::Result<std::result::Result<Value, Value>, RuntimeError> {
        match self.call_user_function(func, args) {
            Ok(v) => Ok(Ok(v)),
            Err(e) => {
                if let Some(exc) = self.active_exception.take() {
                    Ok(Err(exc))
                } else {
                    Err(e)
                }
            }
        }
    }

    /// A C stack frame cannot migrate with a suspended fiber. Keep this call
    /// synchronous and restore every interpreter boundary on error or panic.
    pub(crate) fn call_foreign_inline(
        &mut self,
        callable: Value,
        args: Vec<Value>,
    ) -> Result<Value> {
        let _guard = crate::ffi_extra::InlineCallbackGuard::enter();
        let task = self
            .task_ctx
            .as_ref()
            .map(|ctx| ctx.task.clone())
            .unwrap_or_else(|| Shared::new(TaskInner::done(Value::None)));
        let snapshot = Self::snapshot_task_ctx(task, self);
        let saved_exception = self.active_exception.take();
        if let Some(exception) = &saved_exception {
            self.scheduler_exception_roots.push(exception.clone());
        }
        let saved_flags = (
            self.pending_suspend,
            self.block_suspend,
            self.call_retry_armed,
            self.user_call_deferred,
            self.nested_user_call_suspended,
            self.pending_main_yield,
            self.pending_timeout,
        );
        let saved_sync = self.sync_wait_resume.take();
        let saved_native = self.native_wait.take();
        let saved_ffi = self.ffi_wait.take();
        let saved_retry = self.pending_poll_retry.take();
        self.sync_call_floors.push((
            self.try_stack.len(),
            self.user_call_frames.len(),
            self.fast_ret_sp,
            self.iterators.len(),
        ));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.call_value_poll(callable, args, DictMap::new())
        }))
        .map_err(|_| RuntimeError::io_err("inline callback panicked"))
        .and_then(|result| result)
        .and_then(|result| match result {
            InterpreterResult::Value(value) => Ok(value.unwrap_or(Value::None)),
            _ => Err(RuntimeError::io_err(
                "inline C callback cannot suspend or yield",
            )),
        });
        self.sync_call_floors.pop();
        let _discarded = self.capture_fiber(&snapshot);
        self.active_exception = saved_exception;
        if self.active_exception.is_some() {
            self.scheduler_exception_roots.pop();
        }
        (
            self.pending_suspend,
            self.block_suspend,
            self.call_retry_armed,
            self.user_call_deferred,
            self.nested_user_call_suspended,
            self.pending_main_yield,
            self.pending_timeout,
        ) = saved_flags;
        self.sync_wait_resume = saved_sync;
        self.native_wait = saved_native;
        self.ffi_wait = saved_ffi;
        self.pending_poll_retry = saved_retry;
        result
    }

    /// 若尚未在定义处绑定类型注解，立即求值并缓存（方法等未走 `ResolveFuncTypes` 的路径）。
    pub(super) fn ensure_func_types_resolved(
        &mut self,
        func: Arc<FunctionObject>,
    ) -> Result<Arc<FunctionObject>> {
        if func.types_resolved() {
            return Ok(func);
        }
        let mut f = (*func).clone();
        types::bind_function_annotations(self, &mut f)?;
        Ok(Arc::new(f))
    }

    pub(super) fn check_strong_params(
        &mut self,
        func: &FunctionObject,
        args: &[Value],
    ) -> Result<()> {
        for (i, param) in func.params.iter().enumerate() {
            if param.is_variadic {
                continue;
            }
            if !param.type_strong {
                continue;
            }
            let Some(ty) = func.param_types.get(i).and_then(|t| t.as_ref()) else {
                continue;
            };
            if let Some(val) = args.get(i) {
                if let Some(detail) = types::type_check_error(self, val, ty) {
                    let msg = format!("parameter '{}': {detail}", param.name);
                    let exc = exceptions::make_exception(self, "TypeError", msg)?;
                    self.throw_value(exc)?;
                } else {
                    types::seal_container_contract(self, val, ty);
                }
            }
        }
        Ok(())
    }

    pub(super) fn apply_implicit_param_converts(
        &mut self,
        func: &FunctionObject,
        mut args: Vec<Value>,
    ) -> Result<Vec<Value>> {
        for (i, param) in func.params.iter().enumerate() {
            if !param.implicit {
                continue;
            }
            let Some(ty_val) = func.param_types.get(i).and_then(|t| t.as_ref()) else {
                continue;
            };
            let Some(val) = args.get(i).cloned() else {
                continue;
            };
            if types::type_accepts(self, &val, ty_val) {
                continue;
            }
            let type_name = types::type_value_base(ty_val)
                .map(str::to_string)
                .ok_or_else(|| {
                    RuntimeError::type_err(format!(
                        "parameter '{}': cannot resolve implicit convert target type",
                        param.name
                    ))
                })?;
            match self.convert_type(Value::type_ref(type_name), val) {
                Ok(converted) => {
                    args[i] = converted;
                }
                Err(e) => {
                    let msg = format!("parameter '{}': implicit convert failed: {e}", param.name);
                    let exc = exceptions::make_exception(self, "TypeError", msg)?;
                    self.throw_value(exc)?;
                }
            }
        }
        Ok(args)
    }

    pub(crate) fn check_list_element_write(
        &mut self,
        list: &Shared<Vec<Value>>,
        elem: &Value,
    ) -> Result<()> {
        let ptr = list.as_ptr() as usize;
        let Some(ty) = self.list_element_contracts.get(&ptr).cloned() else {
            return Ok(());
        };
        self.check_element_against(&ty, elem, "[*]")
    }

    pub(crate) fn check_dict_write(
        &mut self,
        dict: &Shared<crate::value::DictMap>,
        key: &Value,
        val: &Value,
    ) -> Result<()> {
        let ptr = dict.as_ptr() as usize;
        let Some((kty, vty)) = self.dict_contracts.get(&ptr).cloned() else {
            return Ok(());
        };
        self.check_element_against(&kty, key, "[key]")?;
        self.check_element_against(&vty, val, &format!("[{}]", key.print_string()))
    }

    pub(crate) fn check_set_element_write(
        &mut self,
        set: &Shared<crate::value::SetMap>,
        elem: &Value,
    ) -> Result<()> {
        let ptr = set.as_ptr() as usize;
        let Some(ty) = self.set_element_contracts.get(&ptr).cloned() else {
            return Ok(());
        };
        self.check_element_against(&ty, elem, "{*}")
    }

    pub(super) fn check_element_against(
        &mut self,
        ty: &Value,
        elem: &Value,
        path: &str,
    ) -> Result<()> {
        if types::type_accepts(self, elem, ty) {
            return Ok(());
        }
        let msg = format!(
            "expected {}, got {} at {path}",
            type_value_display(ty),
            elem.type_name()
        );
        self.raise_type_error(msg)
    }

    pub(crate) fn call_user_function(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
    ) -> Result<Value> {
        self.call_user_function_with_keywords(func, args, DictMap::new())
    }

    pub(super) fn call_user_function_with_keywords(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<Value> {
        match self.call_user_function_poll(func, args, kwargs)? {
            InterpreterResult::Value(v) => Ok(v.unwrap_or(Value::None)),
            InterpreterResult::Suspended => {
                self.nested_user_call_suspended = true;
                Ok(Value::None)
            }
            InterpreterResult::DebugBreak => Err(RuntimeError::msg(
                "internal error: debug break outside debugger session",
            )),
            InterpreterResult::Yielded(_) => Err(RuntimeError::msg(
                "internal error: generator yield outside iterator",
            )),
        }
    }

    /// opcode Call 之后：处理重试、延迟调用、以及嵌套用户函数挂起。
    pub(super) fn finish_value_call(&mut self, result: Value) -> Result<()> {
        if self.nested_user_call_suspended {
            if self.task_ctx.is_none() {
                self.pending_suspend = true;
            }
            return Ok(());
        }
        if self.call_retry_armed {
            self.call_retry_armed = false;
            return Ok(());
        }
        if !self.user_call_deferred && self.active_exception.is_none() {
            self.push_value(result);
        }
        Ok(())
    }

    pub(super) fn take_task_suspend(&mut self) -> Result<InterpreterResult> {
        if self.task_ctx.is_some() {
            return self.complete_task_suspend();
        }
        if self.nested_user_call_suspended {
            self.nested_user_call_suspended = false;
            self.pending_suspend = false;
            return Ok(InterpreterResult::Suspended);
        }
        self.complete_task_suspend()
    }

    pub(super) fn call_user_function_poll(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<InterpreterResult> {
        let bound = self.bind_call_arguments(&func, args, kwargs)?;
        if func.is_generator() {
            return Ok(InterpreterResult::Value(Some(
                self.make_generator_iterator(func, bound)?,
            )));
        }
        let stack_base = self.stack_sp;
        let stop_depth = self.user_call_frames.len();
        let saved_deferred = self.user_call_deferred;
        self.sync_call_floors.push((
            self.try_stack.len(),
            stop_depth,
            self.fast_ret_sp,
            self.iterators.len(),
        ));
        let result = (|| {
            self.setup_user_call(func, bound, false)?;
            self.run_interpreter(Some(stop_depth))
        })();
        self.sync_call_floors.pop();
        self.user_call_deferred = saved_deferred;
        match result? {
            InterpreterResult::Value(v) => {
                self.op_truncate(stack_base);
                Ok(InterpreterResult::Value(Some(v.unwrap_or(Value::None))))
            }
            InterpreterResult::Suspended => Ok(InterpreterResult::Suspended),
            InterpreterResult::DebugBreak => Ok(InterpreterResult::DebugBreak),
            InterpreterResult::Yielded(v) => Ok(InterpreterResult::Yielded(v)),
        }
    }

    pub(super) fn setup_user_call(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
        reenter: bool,
    ) -> Result<()> {
        if self.user_call_frames.len() >= self.cached_max_depth {
            return Err(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
        }
        let func = self.ensure_func_types_resolved(func)?;
        if !reenter {
            self.note_jit_call_func(&func);
        }
        let saved_conversion_caps = self.enter_function_caps(&func);
        let converted = self.apply_implicit_param_converts(&func, args);
        self.caps = saved_conversion_caps;
        let args = converted?;
        if self.active_exception.is_some() {
            return Ok(());
        }
        self.check_strong_params(&func, &args)?;
        if self.active_exception.is_some() {
            return Ok(());
        }

        if func.track_frames() {
            let call_line = self.current_line();
            self.func_frames.push(FuncFrame {
                name: func.name.clone(),
                file: self.source_file.clone(),
                line: call_line,
            });
        }

        if !reenter {
            self.func_stack.push(func.clone());
        }

        if func.uses_name_map() {
            self.name_to_slot.push(Some(FxHashMap::default()));
        } else {
            self.name_to_slot.push(None);
        }
        self.local_consts.push(LocalConstState::default());

        let captured_len = func
            .captured
            .as_ref()
            .map_or(0, std::collections::HashMap::len);
        let frame_size = func.frame_slots.max(func.params.len() + captured_len);
        let mut locals = self.alloc_local_frame(frame_size);

        let mut slot = func.params.len();
        if func.uses_name_map() {
            if let Some(names) = self.name_to_slot.last_mut().and_then(|m| m.as_mut())
                && let Some(captured) = &func.captured
            {
                let mut caps: Vec<_> = captured.iter().collect();
                caps.sort_by(|a, b| a.0.cmp(b.0));
                for (name, val) in caps {
                    if func.params.iter().any(|p| p.name == *name) {
                        continue;
                    }
                    if slot < locals.len() {
                        locals[slot] = val.clone();
                    }
                    names.insert(name.clone(), slot);
                    slot += 1;
                }
            }
        } else if let Some(captured) = &func.captured {
            let mut caps: Vec<_> = captured.iter().collect();
            caps.sort_by(|a, b| a.0.cmp(b.0));
            for (name, val) in caps {
                if func.params.iter().any(|p| p.name == *name) {
                    continue;
                }
                if slot < locals.len() {
                    locals[slot] = val.clone();
                }
                let _ = name;
                slot += 1;
            }
        }

        for (i, val) in args.into_iter().enumerate() {
            if i < locals.len() {
                locals[i] = val;
            }
            if func.uses_name_map()
                && let Some(names) = self.name_to_slot.last_mut().and_then(|m| m.as_mut())
                && let Some(param) = func.params.get(i)
            {
                names.insert(param.name.clone(), i);
            }
        }
        // 确保所有形参名都在 name map 中（含仅默认值 / *args / **kwargs）。
        if func.uses_name_map()
            && let Some(names) = self.name_to_slot.last_mut().and_then(|m| m.as_mut())
        {
            for (i, param) in func.params.iter().enumerate() {
                names.entry(param.name.clone()).or_insert(i);
            }
        }
        self.locals_stack.push(locals);

        let saved_lw_depth = self.lw_depth;
        let saved_lw_base = self.lw_base;
        let saved_caps = self.enter_function_caps(&func);
        // 脚本未逃逸局部占用 lw 帧；重函数的 LoadFast 走 locals_stack，须暂时摘掉。
        self.lw_depth = 0;
        self.user_call_frames.push(UserCallFrame {
            saved_code: Some(self.code.clone()),
            saved_hot_ops: Some(self.hot_ops.clone()),
            saved_hot_args: Some(self.hot_args.clone()),
            saved_pc: self.pc,
            saved_line_map: Some(self.active_line_map.clone()),
            saved_column_map: Some(self.active_column_map.clone()),
            saved_lightweight_func: self.active_lightweight_func.take(),
            func: func.clone(),
            pushed_func_stack: !reenter,
            pushed_name_frame: true,
            locals_base: self.locals_stack.len().saturating_sub(1),
            saved_lw_depth,
            saved_lw_base,
            saved_caps,
        });
        if func.cooperative_cancel
            && let Some(ctx) = &self.task_ctx
        {
            ctx.task.borrow_mut().cooperative_depth += 1;
        }
        self.code = func.body.clone();
        validate_function_hot(&func, self.script_global_names.len())?;
        self.hot_ops = func.hot.ops.clone();
        self.hot_args = func.hot.args.clone();
        self.active_line_map = func.line_map.clone();
        self.active_column_map = func.column_map.clone();
        self.pc = 0;
        Ok(())
    }

    /// 轻量函数的普通 `Call`（参数已是 `Vec`）：转到栈版入口。
    pub(super) fn setup_lightweight_user_call(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
    ) -> Result<()> {
        let n_args = args.len();
        for a in args {
            self.op_push(StackVal::from_value(a));
        }
        self.setup_lightweight_user_call_stack(func, n_args)
    }

    /// 从操作数栈弹出 `argc` 个参数（顶为最后一参）并进入轻量调用。
    pub(super) fn setup_lightweight_user_call_stack(
        &mut self,
        func: Arc<FunctionObject>,
        argc: usize,
    ) -> Result<()> {
        if self.user_call_frames.len() >= self.cached_max_depth {
            return Err(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
        }
        if self.lw_depth >= self.cached_max_depth {
            return Err(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
        }
        if self.stack_sp < argc {
            return Err(RuntimeError::msg("stack underflow"));
        }

        self.note_jit_call_func(&func);
        self.func_stack.push(func.clone());

        let nslots = func.frame_slots.max(argc);
        let entry_pc = func.entry_pc;
        let frame_slots = func.frame_slots;
        let saved_lw_depth = self.lw_depth;
        let saved_lw_base = self.lw_base;
        let saved_caps = self.enter_function_caps(&func);
        self.user_call_frames.push(UserCallFrame {
            // Lightweight code is selected through this stack-top frame; keep
            // module/heavy-function component Arcs in place instead of cloning
            // and swapping five independent owners per call.
            saved_code: None,
            saved_hot_ops: None,
            saved_hot_args: None,
            saved_pc: self.pc,
            saved_line_map: None,
            saved_column_map: None,
            saved_lightweight_func: self.active_lightweight_func.replace(func.clone()),
            func,
            pushed_func_stack: true,
            pushed_name_frame: false,
            locals_base: 0,
            saved_lw_depth,
            saved_lw_base,
            saved_caps,
        });
        let base = self.lw_sp;
        self.push_lw_base(base);
        self.lw_base = base;
        self.lw_depth += 1;
        self.lw_entry_pc = entry_pc;
        self.lw_frame_slots = frame_slots;
        let need = base + nslots;
        if need > self.lw_slots.len() {
            self.lw_slots.resize(need, StackVal::Empty);
        }
        for i in (0..argc).rev() {
            self.lw_slots[base + i] = self.pop_hot();
        }
        for i in argc..nslots {
            self.lw_slots[base + i] = StackVal::Empty;
        }
        self.lw_sp = need;
        self.pc = entry_pc;
        Ok(())
    }

    pub(super) fn restore_user_call_frame(&mut self, frame: UserCallFrame) {
        if frame.func.cooperative_cancel
            && let Some(ctx) = &self.task_ctx
        {
            let mut task = ctx.task.borrow_mut();
            task.cooperative_depth = task.cooperative_depth.saturating_sub(1);
        }
        let was_lightweight = !frame.pushed_name_frame;
        if !was_lightweight {
            self.code = frame.saved_code.expect("heavy frame saves code");
            self.hot_ops = frame.saved_hot_ops.expect("heavy frame saves hot ops");
            self.hot_args = frame.saved_hot_args.expect("heavy frame saves hot args");
            self.active_line_map = frame.saved_line_map.expect("heavy frame saves line map");
            self.active_column_map = frame
                .saved_column_map
                .expect("heavy frame saves column map");
        }
        self.active_lightweight_func = frame.saved_lightweight_func;
        self.pc = frame.saved_pc;
        self.lw_depth = frame.saved_lw_depth;
        self.lw_base = frame.saved_lw_base;
        self.caps = frame.saved_caps;
        if let Some(func) = self.active_lightweight_func.as_ref() {
            self.lw_entry_pc = func.entry_pc;
            self.lw_frame_slots = func.frame_slots;
        } else {
            self.lw_entry_pc = 0;
            self.lw_frame_slots = 0;
        }
    }

    /// 退回轻量 `CallSelf` 帧到 `floor`（由 `fast_ret_sp` 计数）。
    /// 异常展开与同步调用清理共用，避免两处各写一份。
    pub(super) fn pop_lightweight_frames_until(&mut self, floor: usize) {
        while self.fast_ret_sp > floor {
            self.fast_ret_sp -= 1;
            self.pop_lightweight_frame();
        }
    }

    /// 退回用户调用帧到 `floor`，逐帧恢复作用域、函数栈与代码对象。
    /// heavy 帧压了 `locals_stack`；轻量 `Call` 帧只持有 lw 槽，需按深度回收。
    pub(super) fn pop_user_call_frames_until(&mut self, floor: usize) {
        while self.user_call_frames.len() > floor {
            let Some(frame) = self.user_call_frames.pop() else {
                break;
            };
            if frame.pushed_name_frame {
                self.leave_scope();
            } else if self.lw_depth > frame.saved_lw_depth {
                self.pop_lightweight_frame();
            }
            if frame.func.track_frames() {
                self.func_frames.pop();
            }
            if frame.pushed_func_stack {
                self.func_stack.pop();
            }
            self.restore_user_call_frame(frame);
        }
    }

    pub(super) fn complete_user_return_instruction(
        &mut self,
        leave_scope: bool,
        result: Value,
    ) -> Result<Option<Value>> {
        // 防御：清掉当前调用帧内未走 EndTry 的 try 帧（codegen 应已清理 with；此处防泄漏）。
        let depth = self.user_call_frames.len();
        while self
            .try_stack
            .last()
            .is_some_and(|f| f.user_call_depth >= depth)
        {
            self.try_stack.pop();
        }

        if leave_scope
            && self
                .user_call_frames
                .last()
                .is_some_and(|f| f.pushed_name_frame)
        {
            self.leave_scope();
        }

        if self.user_call_frames.is_empty() {
            self.flush_script_fast_locals();
            self.push_value(result);
            self.pc = self.code.len();
            return Ok(Some(self.stack_top()));
        }

        let frame = self
            .user_call_frames
            .pop()
            .expect("user_call_frames non-empty on return (theoretically unreachable)");
        if frame.func.return_strong()
            && let Some(ref ty) = frame.func.return_type_value
        {
            if let Some(detail) = types::type_check_error(self, &result, ty) {
                let msg = format!("return: {detail}");
                if frame.pushed_name_frame {
                    self.leave_scope();
                }
                if frame.func.track_frames() {
                    self.func_frames.pop();
                }
                if frame.pushed_func_stack {
                    self.func_stack.pop();
                }
                self.restore_user_call_frame(frame);
                let exc = exceptions::make_exception(self, "TypeError", msg)?;
                self.throw_value(exc)?;
                return Ok(None);
            }
            types::seal_container_contract(self, &result, ty);
        }

        if frame.pushed_name_frame {
            self.leave_scope();
        }
        if frame.func.track_frames() {
            self.func_frames.pop();
        }
        if frame.pushed_func_stack {
            self.func_stack.pop();
        }
        self.restore_user_call_frame(frame);
        self.push_return_value(result);
        Ok(None)
    }

    pub(super) fn unwind_user_calls_on_error(&mut self) -> Result<()> {
        // 任务失败：保留纤程状态，由 scheduler 的 capture_fiber 按 stop_* 裁剪；
        // 若此处 restore 任务帧会先把 code/pc 搅成宿主再 capture，状态损坏。
        if self.task_ctx.is_some() {
            return Ok(());
        }
        // 生成器 resume 内的异常由 `resume_generator` 展开到生成器边界；
        // 这里若提前展开，会把调用者帧一起弹掉，catch 将落在错误的作用域。
        if !self.generator_run.is_empty() {
            return Ok(());
        }
        let (stop_try, stop_depth, stop_fast, stop_iters) = self
            .sync_call_floors
            .last()
            .copied()
            .unwrap_or((0, 0, 0, 0));
        while self.fast_ret_sp > stop_fast {
            self.fast_ret_sp -= 1;
            self.pop_lightweight_frame();
        }
        self.pop_user_call_frames_until(stop_depth);
        if self.generator_run.is_empty() {
            self.try_stack.truncate(stop_try);
            self.iterators.truncate(stop_iters);
        }
        Ok(())
    }

    /// 在 unwind 前快照调用栈，供诊断展示。
    pub(super) fn record_error_stack(&mut self) {
        // `await` 失败任务时已有任务内栈，别用主纤程的 `<module>` 单帧覆盖。
        if self.keep_task_error_stack {
            self.keep_task_error_stack = false;
            return;
        }
        let mut frames = Vec::new();
        // 轻量调用不交换 heavy 组件 Arc（saved_line_map 为 None）。此时
        // active_line_map 仍是调用方的表；兜底绝不能用被调函数自己的
        // line_map，否则调用方的 pc 会被映到被调函数的行号上（调用者帧
        // 显示成被调函数体里的语句，且只在「叶子函数内抛错」时出现）。
        for (i, ucf) in self.user_call_frames.iter().enumerate() {
            let (func, file, source) = if i == 0 {
                (
                    "<module>".to_string(),
                    self.source_file.clone(),
                    self.current_source.clone(),
                )
            } else {
                let caller = &self.user_call_frames[i - 1].func;
                (
                    caller.name.clone(),
                    caller.source_file.clone(),
                    caller.source.clone(),
                )
            };
            let caller_line_map: &Vec<usize> = ucf
                .saved_line_map
                .as_deref()
                .unwrap_or(self.active_line_map.as_ref());
            let caller_column_map: &Vec<usize> = ucf
                .saved_column_map
                .as_deref()
                .unwrap_or(self.active_column_map.as_ref());
            frames.push(ErrorStackFrame {
                func,
                file,
                line: Self::line_from_map(caller_line_map, ucf.saved_pc),
                column: Self::line_from_map(caller_column_map, ucf.saved_pc).max(1),
                source,
            });
        }

        let (func, file, source) = if let Some(f) = self.func_stack.last() {
            (f.name.clone(), f.source_file.clone(), f.source.clone())
        } else {
            (
                "<module>".to_string(),
                self.source_file.clone(),
                self.current_source.clone(),
            )
        };
        frames.push(ErrorStackFrame {
            func,
            file,
            line: self.current_line(),
            column: self.current_column().max(1),
            source,
        });
        self.last_error_stack = frames;
    }

    pub fn take_error_stack(&mut self) -> Vec<ErrorStackFrame> {
        std::mem::take(&mut self.last_error_stack)
    }

    pub(super) fn finish_uncaught(&mut self, e: RuntimeError) -> Result<InterpreterResult> {
        let finalized = self.finalize_runtime_error(e);
        if let Some(dbg) = &self.debug
            && self.task_ctx.is_none()
        {
            let mut st = dbg.borrow_mut();
            if st.exception_uncaught {
                st.last_uncaught = Some(finalized.uncaught_line());
                st.request_break(crate::debug::StopReason::Uncaught);
                crate::debug::mark_stopped(self, &mut st);
                return Ok(InterpreterResult::DebugBreak);
            }
        }
        Err(finalized)
    }

    /// 无偏 `0..bound`（bound > 0）；xorshift* + Lemire。
    pub(super) fn select_rng_below(&mut self, bound: usize) -> usize {
        debug_assert!(bound > 0);
        let mut x = self.select_rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if x == 0 {
            x = 0xA5A5_A5A5_A5A5_A5A5;
        }
        self.select_rng = x;
        let bound = bound as u64;
        let mut m = u128::from(x) * u128::from(bound);
        let mut lo = m as u64;
        if lo < bound {
            let thresh = bound.wrapping_neg() % bound;
            while lo < thresh {
                x = self.select_rng;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.select_rng = x;
                m = u128::from(x) * u128::from(bound);
                lo = m as u64;
            }
        }
        (m >> 64) as usize
    }

    pub(crate) fn dispatch_overload(
        &mut self,
        overloads: &[Arc<FunctionObject>],
        args: &[Value],
    ) -> Result<Value> {
        self.dispatch_overload_with_keywords(overloads, args, DictMap::new())
    }

    pub(super) fn dispatch_overload_with_keywords(
        &mut self,
        overloads: &[Arc<FunctionObject>],
        args: &[Value],
        kwargs: DictMap,
    ) -> Result<Value> {
        let mut best: Option<(usize, Arc<FunctionObject>)> = None;
        let mut binding_error = None;
        let mut any_bound = false;
        for func in overloads {
            let func = self.ensure_func_types_resolved(func.clone())?;
            let bound = match self.bind_call_arguments(&func, args.to_vec(), kwargs.clone()) {
                Ok(bound) => {
                    any_bound = true;
                    bound
                }
                Err(error) => {
                    binding_error.get_or_insert(error);
                    continue;
                }
            };
            if let Some(score) = types::dispatch_match_score(self, &func, &bound)
                && best.as_ref().is_none_or(|(s, _)| score < *s)
            {
                best = Some((score, func));
            }
        }
        if let Some((_, func)) = best {
            return self.call_user_function_with_keywords(func, args.to_vec(), kwargs);
        }
        if !any_bound && let Some(error) = binding_error {
            return Err(error);
        }
        Err(RuntimeError::type_err("no matching overload"))
    }
}
