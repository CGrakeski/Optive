//! 热点字节码快路径、融合整数运算与 fast slot 存取。

use super::support::*;
use super::*;

impl Vm {
    pub(super) fn alloc_local_frame(&mut self, size: usize) -> Vec<Value> {
        if let Some(mut frame) = self.local_frame_pool.pop()
            && frame.capacity() >= size
        {
            frame.clear();
            frame.resize(size, Value::None);
            return frame;
        }
        vec![Value::None; size]
    }

    pub(super) fn recycle_local_frame(&mut self, mut frame: Vec<Value>) {
        if self.local_frame_pool.len() < 64 {
            frame.clear();
            self.local_frame_pool.push(frame);
        }
    }

    #[inline]
    pub(super) const fn jump_to_pc(&mut self, pc: usize) {
        self.pc = pc;
    }

    /// `target == code.len()` 视为隐式返回；越界则失败关闭。
    pub(super) fn jump_or_halt(&mut self, target: usize) -> Result<()> {
        let code_len = self.current_code().len();
        if target > code_len {
            return Err(RuntimeError::msg(format!(
                "internal: goto target {target} out of range (code len {})",
                code_len
            )));
        }
        self.jump_to_pc(target);
        Ok(())
    }

    /// 返回栈顶元素为 [Value]；空栈时返回 None。
    pub fn stack_top(&self) -> Value {
        if self.stack_sp == 0 {
            Value::None
        } else {
            self.stack[self.stack_sp - 1].to_value()
        }
    }

    #[inline(always)]
    pub(super) fn ensure_op_stack(&mut self, min_cap: usize) {
        if self.stack.len() < min_cap {
            self.stack.resize(min_cap, StackVal::Empty);
        }
    }

    #[inline(always)]
    pub(super) fn op_push(&mut self, v: StackVal) {
        let sp = self.stack_sp;
        if sp < self.stack.len() {
            // SAFETY: sp < stack.len() 刚检查。
            unsafe {
                *self.stack.get_unchecked_mut(sp) = v;
            }
        } else {
            self.stack.push(v);
        }
        self.stack_sp = sp + 1;
    }

    #[inline(always)]
    pub(super) fn op_push_int(&mut self, n: i64) {
        let sp = self.stack_sp;
        if sp < self.stack.len() {
            // SAFETY: sp < stack.len() 刚检查。
            unsafe {
                *self.stack.get_unchecked_mut(sp) = StackVal::Int(n);
            }
        } else {
            self.stack.push(StackVal::Int(n));
        }
        self.stack_sp = sp + 1;
    }

    #[inline(always)]
    pub(super) fn op_push_bool(&mut self, b: bool) {
        let sp = self.stack_sp;
        if sp < self.stack.len() {
            // SAFETY: sp < stack.len() 刚检查。
            unsafe {
                *self.stack.get_unchecked_mut(sp) = StackVal::Bool(b);
            }
        } else {
            self.stack.push(StackVal::Bool(b));
        }
        self.stack_sp = sp + 1;
    }

    /// 弹出：Int/Bool/Empty 用 `mem::replace` 取出（编译器可优化为寄存器搬运）；
    /// 仅 Heap 需清空槽位以防双重释放。
    #[inline(always)]
    pub(super) fn op_pop(&mut self) -> StackVal {
        debug_assert!(self.stack_sp > 0);
        let sp = self.stack_sp - 1;
        self.stack_sp = sp;
        // SAFETY: sp < stack_sp（旧值）<= stack.len()，故 sp 在界内。
        // 调用方保证 stack_sp > 0（debug_assert 校验；release 下由上层 pop_hot / 冷路径守卫）。
        unsafe { std::mem::replace(self.stack.get_unchecked_mut(sp), StackVal::Empty) }
    }

    /// 二元 Int 运算就地完成：读 TOS/TOS1，写回 TOS1，sp-=1。成功返回 true。
    #[inline(always)]
    pub(super) fn binop_ints_inplace(&mut self, f: impl FnOnce(i64, i64) -> Option<i64>) -> bool {
        let sp = self.stack_sp;
        if sp < 2 {
            return false;
        }
        // SAFETY: sp >= 2 且 sp <= stack.len()（栈不变量：stack_sp <= stack.len()），
        // 故 sp-2、sp-1 均在界内。先把 i64 拷出来（Copy），结束对 stack 的不可变借用，
        // 再写回，避免借用冲突。
        let (xr, yr) = unsafe {
            match (
                self.stack.get_unchecked(sp - 2),
                self.stack.get_unchecked(sp - 1),
            ) {
                (StackVal::Int(x), StackVal::Int(y)) => (*x, *y),
                _ => return false,
            }
        };
        if let Some(r) = f(xr, yr) {
            // SAFETY: 同上，sp-2 在界内。
            unsafe {
                *self.stack.get_unchecked_mut(sp - 2) = StackVal::Int(r);
            }
            self.stack_sp = sp - 1;
            true
        } else {
            false
        }
    }

    /// 二元 Int 比较就地：结果 Bool 写在 TOS1，sp-=1。
    #[inline(always)]
    pub(super) fn cmp_ints_inplace(&mut self, f: impl FnOnce(i64, i64) -> bool) -> bool {
        let sp = self.stack_sp;
        if sp < 2 {
            return false;
        }
        // SAFETY: sp >= 2 且 sp <= stack.len()，故 sp-2、sp-1 在界内。
        let (xr, yr) = unsafe {
            match (
                self.stack.get_unchecked(sp - 2),
                self.stack.get_unchecked(sp - 1),
            ) {
                (StackVal::Int(x), StackVal::Int(y)) => (*x, *y),
                _ => return false,
            }
        };
        // SAFETY: 同上。
        unsafe {
            *self.stack.get_unchecked_mut(sp - 2) = StackVal::Bool(f(xr, yr));
        }
        self.stack_sp = sp - 1;
        true
    }

    #[inline(always)]
    pub(super) fn op_clear(&mut self) {
        self.op_truncate(0);
    }

    #[inline(always)]
    pub(super) fn op_truncate(&mut self, len: usize) {
        if len < self.stack_sp {
            for i in len..self.stack_sp {
                self.stack[i] = StackVal::Empty;
            }
            self.stack_sp = len;
        }
    }

    #[inline(always)]
    pub(super) fn op_last_value(&self) -> Option<Value> {
        if self.stack_sp == 0 {
            None
        } else {
            Some(self.stack[self.stack_sp - 1].to_value())
        }
    }

    #[inline]
    pub(super) fn push_value(&mut self, v: Value) {
        self.track_value(&v);
        self.op_push(StackVal::from_value(v));
        self.maybe_auto_gc();
    }

    /// Push a returned value without involving the object tracker when the
    /// value is represented entirely inline. Heap-backed values retain the
    /// normal tracking and automatic-GC path.
    #[inline]
    pub(super) fn push_return_value(&mut self, v: Value) {
        match v {
            Value::None => self.op_push(StackVal::Empty),
            Value::Bool(b) => self.op_push_bool(b),
            Value::Num(Num::Small(n)) => self.op_push_int(n),
            other => self.push_value(other),
        }
    }

    #[inline(always)]
    pub(super) fn push_int(&mut self, n: i64) {
        self.op_push_int(n);
    }

    #[inline(always)]
    pub(super) fn push_bool(&mut self, b: bool) {
        self.op_push_bool(b);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn set_hot_error(&mut self, e: RuntimeError) {
        self.hot_error = Some(e);
        self.hot_failed = true;
    }

    #[inline(always)]
    pub(super) fn push_fast_ret(&mut self, pc: usize) {
        let sp = self.fast_ret_sp;
        if sp < self.fast_ret_pcs.len() {
            // SAFETY: sp < fast_ret_pcs.len() 刚检查。
            self.fast_ret_pcs[sp] = pc;
        } else {
            self.fast_ret_pcs.push(pc);
        }
        self.fast_ret_sp = sp + 1;
    }

    #[inline(always)]
    pub(super) fn pop_fast_ret(&mut self) -> Option<usize> {
        let sp = self.fast_ret_sp;
        if sp == 0 {
            return None;
        }
        let sp = sp - 1;
        self.fast_ret_sp = sp;
        // SAFETY: sp < fast_ret_sp（旧值）<= fast_ret_pcs.len()。
        Some(self.fast_ret_pcs[sp])
    }

    #[inline(always)]
    pub(super) fn push_lw_base(&mut self, base: usize) {
        let sp = self.lw_bases_sp;
        if sp < self.lw_bases.len() {
            // SAFETY: sp < lw_bases.len() 刚检查。
            self.lw_bases[sp] = base;
        } else {
            self.lw_bases.push(base);
        }
        self.lw_bases_sp = sp + 1;
    }

    #[inline(always)]
    pub(super) fn call_self_lightweight(
        &mut self,
        argc: usize,
        entry_pc: usize,
        frame_slots: usize,
    ) {
        if self.lw_depth >= self.cached_max_depth {
            self.set_hot_error(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
            return;
        }
        self.note_jit_call_current();
        self.push_fast_ret(self.pc);
        let base = self.lw_sp;
        self.push_lw_base(base);
        self.lw_base = base;
        self.lw_depth += 1;
        let nslots = frame_slots.max(argc);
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
    }

    /// Convert a hot-path failure recorded by a helper into a normal error so
    /// cold dispatch (e.g. `StepAction::CallSelf`) cannot continue on stale state.
    pub(super) fn take_hot_failure(&mut self) -> Result<()> {
        if !self.hot_failed {
            return Ok(());
        }
        self.hot_failed = false;
        Err(self
            .hot_error
            .take()
            .unwrap_or_else(|| RuntimeError::msg("hot path error")))
    }

    pub(super) fn local_set(&mut self, slot: usize, val: Value) {
        self.track_value(&val);
        if self.lw_depth != 0 {
            let idx = self.lw_base + slot;
            if idx >= self.lw_slots.len() {
                self.lw_slots.resize(idx + 1, StackVal::Empty);
            }
            if idx >= self.lw_sp {
                self.lw_sp = idx + 1;
            }
            self.lw_slots[idx] = StackVal::from_value(val);
            return;
        }
        if let Some(frame) = self.locals_stack.last_mut() {
            if slot >= frame.len() {
                frame.resize(slot + 1, Value::None);
            }
            frame[slot] = val;
        }
    }

    pub(super) fn scope_name_map_mut(&mut self, frame: usize) -> &mut FxHashMap<String, usize> {
        self.name_to_slot[frame].get_or_insert_with(FxHashMap::default)
    }

    #[inline(always)]
    pub(super) fn store_fast_sv(&mut self, slot: usize, val: StackVal) {
        if self.lw_depth != 0 {
            let idx = self.lw_base + slot;
            if idx >= self.lw_slots.len() {
                self.lw_slots.resize(idx + 1, StackVal::Empty);
            }
            if idx >= self.lw_sp {
                self.lw_sp = idx + 1;
            }
            // SAFETY: 上面已保证 idx < lw_slots.len()。
            unsafe {
                *self.lw_slots.get_unchecked_mut(idx) = val;
            }
            return;
        }
        if let Some(frame) = self.locals_stack.last_mut()
            && slot < frame.len()
            && let Value::Cell(cell) = &frame[slot]
        {
            *cell.borrow_mut() = val.into_value();
            return;
        }
        self.local_set(slot, val.into_value());
    }

    #[inline(always)]
    pub(super) fn lw_slot_int(&self, slot: usize) -> Option<i64> {
        if self.lw_depth == 0 {
            return None;
        }
        let idx = self.lw_base + slot;
        if idx >= self.lw_sp {
            return None;
        }
        match unsafe { self.lw_slots.get_unchecked(idx) } {
            StackVal::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// Identify destinations that can be overwritten without a heap drop or a
    /// shared Cell update. Operand reads handle shared captures separately.
    #[inline(always)]
    pub(super) fn plain_slot_int(&self, slot: usize) -> Option<i64> {
        if self.lw_depth != 0 {
            return self.lw_slot_int(slot);
        }
        match self.locals_stack.last()?.get(slot)? {
            Value::Num(Num::Small(value)) => Some(*value),
            _ => None,
        }
    }

    /// Match LoadFast's integer and shared-capture reads without materializing
    /// an operand stack value. Shared captures retain their ordinary lock.
    #[inline(always)]
    pub(super) fn fused_operand_int(&self, slot: usize) -> Option<i64> {
        if self.lw_depth != 0 {
            return self.lw_slot_int(slot);
        }
        match self.locals_stack.last()?.get(slot)? {
            Value::Num(Num::Small(value)) => Some(*value),
            Value::Cell(cell) => match &*cell.borrow() {
                Value::Num(Num::Small(value)) => Some(*value),
                _ => None,
            },
            _ => None,
        }
    }

    #[inline(always)]
    pub(super) fn store_nonplain_int(&mut self, slot: usize, value: i64) {
        self.store_fast_sv(slot, StackVal::Int(value));
    }

    /// # Safety
    /// Caller proved the existing destination is a plain inline integer and
    /// has not changed its frame since that check.
    #[inline(always)]
    pub(super) unsafe fn store_plain_int(&mut self, slot: usize, value: i64) {
        if self.lw_depth != 0 {
            // SAFETY: the caller checked plain_slot_int, which delegates to
            // lw_slot_int in this frame, and has not changed the frame.
            unsafe { self.overwrite_lw_int(slot, value) };
        } else {
            self.store_fast_sv(slot, StackVal::Int(value));
        }
    }

    #[inline(always)]
    pub(super) fn unfused_local_load(&mut self, pc: usize, slot: usize) -> HotFlow {
        self.pc = pc + 1;
        self.op_push(self.load_fast_sv(slot));
        HotFlow::Cont
    }

    #[inline(always)]
    pub(super) fn unfused_push_small(&mut self, pc: usize, value: i64) -> HotFlow {
        self.pc = pc + 1;
        self.op_push_int(value);
        HotFlow::Cont
    }

    /// Replace an existing inline integer without entering the generic store,
    /// whose heap drop/resize paths can affect the fused integer loop's code.
    ///
    /// # Safety
    /// `lw_slot_int(slot)` must have returned Some, and the lightweight frame
    /// and that slot must not have changed since that read. An Int owns no heap
    /// allocation, so overwriting it without running Drop is safe.
    #[inline(always)]
    pub(super) unsafe fn overwrite_lw_int(&mut self, slot: usize, value: i64) {
        unsafe {
            debug_assert!(self.lw_slot_int(slot).is_some());
            self.lw_slots
                .as_mut_ptr()
                .add(self.lw_base + slot)
                .write(StackVal::Int(value));
        }
    }

    /// Complete a lightweight return sourced from a local slot. Keeping this
    /// out of the opcode dispatcher avoids inflating its instruction-cache
    /// footprint while preserving the inline integer representation.
    #[inline(never)]
    pub(super) fn finish_lightweight_fast_return(
        &mut self,
        slot: usize,
        ret_pc: usize,
        known_int: Option<i64>,
    ) {
        if let Some(n) = known_int.or_else(|| self.lw_slot_int(slot)) {
            self.pop_lightweight_frame();
            self.pc = ret_pc;
            self.op_push_int(n);
        } else {
            let result = self.load_fast_sv(slot);
            self.pop_lightweight_frame();
            self.pc = ret_pc;
            self.op_push(result);
        }
    }

    pub(super) fn push_fast_cmp_imm(
        &mut self,
        slot: usize,
        imm: i64,
        method: &str,
        pred: impl Fn(std::cmp::Ordering) -> bool,
    ) -> Result<()> {
        let sv = self.load_fast_sv(slot);
        if let StackVal::Int(n) = sv {
            self.op_push_bool(pred(n.cmp(&imm)));
            return Ok(());
        }
        let a = sv.into_value();
        let ord = match &a {
            Value::Num(n) => n.cmp_num(&Num::Small(imm)),
            #[cfg(feature = "python")]
            Value::Python(_) => {
                let b = Value::Num(Num::Small(imm));
                let result = if method == "__eq__" {
                    self.dispatch_eq(&a, &b)?
                } else {
                    self.dispatch_compare(&a, &b, method, |a, b| Ok(pred(compare_values(a, b)?)))?
                };
                self.op_push_bool(result);
                return Ok(());
            }
            // 融合的 `slot == imm` 对非 num 值也必须走总相等分派（包括 struct
            // `__eq__`），不能把跨类型相等当成与数字比较的类型错误。
            _ if method == "__eq__" => {
                let b = Value::Num(Num::Small(imm));
                let result = self.dispatch_eq(&a, &b)?;
                self.op_push_bool(result);
                return Ok(());
            }
            _ => {
                let _ = method;
                return Err(RuntimeError::type_err(format!(
                    "cannot compare {} with number",
                    a.type_name()
                )));
            }
        };
        self.op_push_bool(pred(ord));
        Ok(())
    }

    #[inline(always)]
    pub(super) fn load_fast_sv(&self, slot: usize) -> StackVal {
        if self.lw_depth != 0 {
            let idx = self.lw_base + slot;
            if idx < self.lw_sp {
                // SAFETY: idx < lw_sp <= lw_slots.len()。
                return unsafe { self.lw_slots.get_unchecked(idx).copy_imm() };
            }
            return StackVal::Empty;
        }
        // 函数内的 `{ }` 块（EnterScope）会压入新的空 locals 帧，但局部槽编号
        // 是函数级唯一的：当前帧没有该槽时向外层帧回退，才能引用外层局部
        // （以及 eval/quote 展开注入的捕获变量）。
        for frame in self.locals_stack.iter().rev() {
            if slot < frame.len() {
                // SAFETY: slot < frame.len()。
                return match &frame[slot] {
                    Value::Cell(c) => match &*c.borrow() {
                        Value::Num(Num::Small(n)) => StackVal::Int(*n),
                        Value::None => StackVal::Empty,
                        Value::Bool(b) => StackVal::Bool(*b),
                        v => StackVal::from_value(v.clone()),
                    },
                    Value::Num(Num::Small(n)) => StackVal::Int(*n),
                    Value::None => StackVal::Empty,
                    Value::Bool(b) => StackVal::Bool(*b),
                    v => StackVal::from_value(v.clone()),
                };
            }
        }
        StackVal::Empty
    }

    #[inline(always)]
    pub(super) fn pop_lightweight_frame(&mut self) {
        let n = self.lw_bases_sp;
        if n == 0 {
            return;
        }
        let n = n - 1;
        self.lw_bases_sp = n;
        // SAFETY: n < lw_bases_sp（旧值）<= lw_bases.len()。
        let base = self.lw_bases[n];
        // 只清理 Heap 槽（防止 Rc/Box 延迟释放）；Int/Bool/Empty 无析构，
        // 下次 call_self 会覆盖，跳过可省去大量空写。
        for i in base..self.lw_sp {
            if matches!(self.lw_slots[i], StackVal::Heap(_) | StackVal::Func(_)) {
                self.lw_slots[i] = StackVal::Empty;
            }
        }
        self.lw_sp = base;
        self.lw_depth -= 1;
        self.lw_base = if n == 0 {
            0
        } else {
            // SAFETY: n >= 1 且 n < lw_bases.len()。
            self.lw_bases[n - 1]
        };
    }

    #[inline(always)]
    pub(super) fn pop_sv(&mut self) -> Result<StackVal> {
        if self.stack_sp == 0 {
            return Err(RuntimeError::msg("stack underflow"));
        }
        Ok(self.op_pop())
    }

    /// 热路径弹出：不返回 Result；下溢时标记热失败并返回 Empty。
    #[inline(always)]
    pub(super) fn pop_hot(&mut self) -> StackVal {
        if self.stack_sp == 0 {
            debug_assert!(false, "stack underflow on hot path");
            self.set_hot_error(RuntimeError::msg("stack underflow"));
            return StackVal::Empty;
        }
        self.op_pop()
    }

    /// 通用加法慢路径：快路径类型不匹配时分发到运算符重载。
    #[inline]
    pub(super) fn exec_add_slow(&mut self, a: StackVal, b: StackVal) -> Result<()> {
        let av = a.into_value();
        let bv = b.into_value();
        let result = match (&av, &bv) {
            (Value::Num(_), Value::Num(_)) => av.add(&bv)?,
            (Value::Text(_), Value::Text(_)) => av.add(&bv)?,
            (Value::List(_), Value::List(_)) => av.add(&bv)?,
            _ => self.dispatch_binary_arith(
                &av,
                &bv,
                "__add__",
                "__radd__",
                crate::value::Value::add,
            )?,
        };
        self.push_value(result);
        Ok(())
    }

    #[inline]
    pub(super) fn exec_sub_slow(&mut self, a: StackVal, b: StackVal) -> Result<()> {
        let av = a.into_value();
        let bv = b.into_value();
        let result = match (&av, &bv) {
            (Value::Num(_), Value::Num(_)) => av.sub(&bv)?,
            _ => self.dispatch_binary_arith(
                &av,
                &bv,
                "__sub__",
                "__rsub__",
                crate::value::Value::sub,
            )?,
        };
        self.push_value(result);
        Ok(())
    }

    #[inline]
    pub(super) fn exec_add_text_text(&mut self) -> Result<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        match (a, b) {
            (Value::Text(x), Value::Text(y)) => {
                self.push_value(Value::Text(format!("{x}{y}")));
            }
            (a, b) => {
                let result = a.add(&b)?;
                self.push_value(result);
            }
        }
        Ok(())
    }

    #[inline]
    pub(super) fn exec_add_list_list(&mut self) -> Result<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        match (a, b) {
            (Value::List(x), Value::List(y)) => {
                let mut out = x.borrow().clone();
                out.extend(y.borrow().iter().cloned());
                let val = Value::List(Shared::new(out));
                self.track_value(&val);
                self.push_value(val);
            }
            (a, b) => {
                let result = a.add(&b)?;
                self.push_value(result);
            }
        }
        Ok(())
    }

    #[inline]
    pub(super) fn exec_mul_num(&mut self) -> Result<()> {
        let rhs = self.pop_hot();
        let lhs = self.pop_hot();
        match (lhs, rhs) {
            (StackVal::Int(left), StackVal::Int(right)) => match left.checked_mul(right) {
                Some(product) => self.op_push(StackVal::Int(product)),
                None => self.push_value(Value::Num(Num::from_bigint(
                    num_bigint::BigInt::from(left) * num_bigint::BigInt::from(right),
                ))),
            },
            (lhs, rhs) => {
                let av = lhs.into_value();
                let bv = rhs.into_value();
                let result = match (&av, &bv) {
                    (Value::Num(_), Value::Num(_)) => av.mul(&bv)?,
                    _ => self
                        .dispatch_binary_arith(&av, &bv, "__mul__", "__rmul__", |x, y| x.mul(y))?,
                };
                self.push_value(result);
            }
        }
        Ok(())
    }

    #[inline]
    pub(super) fn exec_div_num(&mut self) -> Result<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        let result = match (&a, &b) {
            (Value::Num(_), Value::Num(_)) => a.div(&b)?,
            _ => self.dispatch_binary_arith(&a, &b, "__div__", "__rdiv__", |x, y| x.div(y))?,
        };
        self.push_value(result);
        Ok(())
    }

    /// 取模慢路径：`H_MOD_NUM` 热路径 Int 快路径失败（除零 / 非 Int）时调用。
    /// 语义与冷路径 `StepAction::Mod` 一致：Int 除零报错，非 Int 走 `__mod__`/`__rmod__`。
    #[inline]
    pub(super) fn exec_mod_num(&mut self) -> Result<()> {
        let rhs = self.pop_hot();
        let lhs = self.pop_hot();
        match (lhs, rhs) {
            (StackVal::Int(left), StackVal::Int(right)) => {
                if right == 0 {
                    return Err(RuntimeError::zero_div_diag());
                }
                if left == i64::MIN && right == -1 {
                    // 数学上 MIN % -1 == 0；避免 Rust 溢出 panic（BigInt 路径无此问题）。
                    self.op_push(StackVal::Int(0));
                    return Ok(());
                }
                // Python-style：余数符号跟随除数（与 rem_num 一致）。
                let mut rem = left % right;
                if rem != 0 && ((rem < 0) != (right < 0)) {
                    rem += right;
                }
                self.op_push(StackVal::Int(rem));
                Ok(())
            }
            (lhs, rhs) => {
                let av = lhs.into_value();
                let bv = rhs.into_value();
                let result = match (&av, &bv) {
                    (Value::Num(_), Value::Num(_)) => av.rem(&bv)?,
                    _ => self
                        .dispatch_binary_arith(&av, &bv, "__mod__", "__rmod__", |x, y| x.rem(y))?,
                };
                self.push_value(result);
                Ok(())
            }
        }
    }

    #[inline]
    pub(super) fn exec_cmp_num(
        &mut self,
        method: &str,
        pred: impl Fn(std::cmp::Ordering) -> bool,
    ) -> Result<()> {
        let b = self.pop_hot();
        let a = self.pop_hot();
        let result = if let (StackVal::Int(x), StackVal::Int(y)) = (&a, &b) {
            pred(x.cmp(y))
        } else {
            let av = a.to_value();
            let bv = b.to_value();
            match (&av, &bv) {
                (Value::Num(_), Value::Num(_)) => {
                    let c = compare_num(&av, &bv)?;
                    pred(if c < 0 {
                        std::cmp::Ordering::Less
                    } else if c > 0 {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    })
                }
                (Value::Text(x), Value::Text(y)) => pred(x.as_str().cmp(y.as_str())),
                _ => {
                    self.dispatch_compare(&av, &bv, method, |x, y| Ok(pred(compare_values(x, y)?)))?
                }
            }
        };
        self.op_push(StackVal::Bool(result));
        Ok(())
    }

    /// # Safety
    /// The caller owns the validated hot arrays for the entire call. `pc` is
    /// in bounds, and each fused opcode has its full encoded span available.
    #[inline(never)]
    pub(super) unsafe fn dispatch_integer_fusion(
        &mut self,
        ops: *const u8,
        hot_args: *const i64,
        pc: usize,
    ) -> HotFlow {
        use crate::hot_code::{
            H_EQ, H_GE, H_GOTO_IF, H_GT, H_LE, H_LOCAL_ARITH, H_LOCAL_ARITH_IMM,
            H_LOCAL_ARITH_IMM_STORE, H_LOCAL_ARITH_STORE, H_LOCAL_CMP_BRANCH, H_LT, H_NE,
            H_STACK_ARITH_IMM, H_STACK_ARITH_IMM_STORE,
        };
        // Read operands here so the ordinary dispatcher does not pass two
        // fat slices plus redundant decoded operands across this call.
        let op = unsafe { *ops.add(pc) };
        let arg = unsafe { *hot_args.add(pc) };
        match op {
            H_LOCAL_CMP_BRANCH => {
                let (lhs, rhs) = crate::hot_code::decode_two_slots(arg);
                let (Some(a), Some(b)) = (self.fused_operand_int(lhs), self.fused_operand_int(rhs))
                else {
                    return self.unfused_local_load(pc, lhs);
                };
                // Encoding and validation prove the complete four-slot span.
                let condition = match unsafe { *ops.add(pc + 2) } {
                    H_LT => a < b,
                    H_LE => a <= b,
                    H_GT => a > b,
                    H_GE => a >= b,
                    H_EQ => a == b,
                    H_NE => a != b,
                    _ => unreachable!("validated fused comparison"),
                };
                let jump_when_true = unsafe { *ops.add(pc + 3) == H_GOTO_IF };
                self.pc = if condition == jump_when_true {
                    unsafe { *hot_args.add(pc + 3) as usize }
                } else {
                    pc + 4
                };
                HotFlow::Cont
            }
            H_LOCAL_ARITH | H_LOCAL_ARITH_IMM | H_LOCAL_ARITH_STORE | H_LOCAL_ARITH_IMM_STORE => {
                let immediate = matches!(op, H_LOCAL_ARITH_IMM | H_LOCAL_ARITH_IMM_STORE);
                let store = matches!(op, H_LOCAL_ARITH_STORE | H_LOCAL_ARITH_IMM_STORE);
                let (lhs, rhs) = crate::hot_code::decode_slot_imm(arg);
                let Some(a) = self.fused_operand_int(lhs) else {
                    return self.unfused_local_load(pc, lhs);
                };
                let b = if immediate {
                    rhs
                } else {
                    let Some(value) = self.fused_operand_int(rhs as u32 as usize) else {
                        return self.unfused_local_load(pc, lhs);
                    };
                    value
                };
                let Some(result) = fused_integer_arithmetic(unsafe { *ops.add(pc + 2) }, a, b)
                else {
                    return self.unfused_local_load(pc, lhs);
                };
                if store {
                    let dst = unsafe { *hot_args.add(pc + 3) as usize };
                    if self.reject_const_fast_store(dst).is_err() {
                        return self.unfused_local_load(pc, lhs);
                    }
                    // Match StoreFast's continuation before a heap value can
                    // be dropped by the normal store (including foreign drops).
                    self.pc = pc + 4;
                    if self.plain_slot_int(dst).is_some() {
                        // SAFETY: the destination is still an inline integer.
                        unsafe { self.store_plain_int(dst, result) };
                    } else {
                        self.store_nonplain_int(dst, result);
                    }
                } else {
                    self.op_push_int(result);
                    self.pc = pc + 3;
                }
                HotFlow::Cont
            }
            H_STACK_ARITH_IMM | H_STACK_ARITH_IMM_STORE => {
                let Some(top) = self.stack_sp.checked_sub(1) else {
                    return self.unfused_push_small(pc, arg);
                };
                let StackVal::Int(a) = (unsafe { self.stack.get_unchecked(top) }) else {
                    return self.unfused_push_small(pc, arg);
                };
                let Some(result) = fused_integer_arithmetic(unsafe { *ops.add(pc + 1) }, *a, arg)
                else {
                    return self.unfused_push_small(pc, arg);
                };
                if op == H_STACK_ARITH_IMM_STORE {
                    let dst = unsafe { *hot_args.add(pc + 2) as usize };
                    if self.reject_const_fast_store(dst).is_err() {
                        return self.unfused_push_small(pc, arg);
                    }
                    // Pop the consumed Int and advance before the ordinary
                    // store, exactly as the original StoreFast operation does.
                    self.stack_sp = top;
                    self.pc = pc + 3;
                    if self.plain_slot_int(dst).is_some() {
                        // SAFETY: the destination is still an inline integer.
                        unsafe { self.store_plain_int(dst, result) };
                    } else {
                        self.store_nonplain_int(dst, result);
                    }
                } else {
                    // SAFETY: top < stack_sp, and the old value was an Int.
                    unsafe {
                        self.stack
                            .as_mut_ptr()
                            .add(top)
                            .write(StackVal::Int(result))
                    };
                    self.pc = pc + 2;
                }
                HotFlow::Cont
            }
            _ => HotFlow::Cold,
        }
    }

    /// 紧凑 u8 热分派。Int 热路径就地改栈，轻量 Ret 不搬返回值。
    /// 必须 `inline(always)`：每指令一次调用的开销在空循环上远大于 I-cache 压力。
    #[inline(always)]
    pub(super) fn dispatch_hot_u8(&mut self, ops: &[u8], hot_args: &[i64], pc: usize) -> HotFlow {
        use crate::hot_code::{
            H_ADD_LIST, H_ADD_NUM, H_ADD_NUM_RET, H_ADD_TEXT, H_CALL, H_CALL_GLOBAL, H_CALL_SELF,
            H_CALL_SELF_FAST_SUB_IMM, H_COLD, H_DIV_NUM, H_EQ, H_GE, H_GOTO, H_GOTO_IF,
            H_GOTO_IF_NOT, H_GOTO_IF_NOT_FAST_LT_IMM, H_GT, H_LABEL, H_LE, H_LOAD_FAST,
            H_LOAD_FAST_ADD_IMM_STORE, H_LOAD_FAST_ADD_STORE, H_LOAD_FAST_EQ_IMM,
            H_LOAD_FAST_GT_IMM, H_LOAD_FAST_LE_IMM, H_LOAD_FAST_LT_IMM, H_LOAD_FAST_MOD_EQ0,
            H_LOAD_FAST_SQR_GT, H_LOAD_FAST_SUB_IMM, H_LOAD_GLOBAL, H_LOOP_COUNTDOWN, H_LT,
            H_MOD_NUM, H_MUL_NUM, H_NE, H_PUSH_BOOL, H_PUSH_SMALL, H_RET, H_RET_FAST,
            H_RET_FAST_IF_LT_IMM, H_RET_LEAVE, H_STORE_FAST, H_STORE_GLOBAL, H_SUB_NUM,
        };
        // SAFETY（已由外层 `'hot` 循环 `if pc >= code_len { break }` 保证）：
        // 进入本函数时 `pc < ops.len()`，且 `HotCode::encode` 保证 `ops.len() == hot_args.len()`。
        let op = unsafe { *ops.get_unchecked(pc) };
        let arg = unsafe { *hot_args.get_unchecked(pc) };
        match op {
            H_PUSH_SMALL => {
                self.pc = pc + 1;
                self.op_push_int(arg);
                HotFlow::Cont
            }
            H_PUSH_BOOL => {
                self.pc = pc + 1;
                self.op_push_bool(arg != 0);
                HotFlow::Cont
            }
            H_LOAD_FAST => {
                self.pc = pc + 1;
                // 轻量帧：绝大多数为 Int，避免 copy_imm 总匹配。
                if self.lw_depth != 0 {
                    let idx = self.lw_base + (arg as usize);
                    if idx < self.lw_sp {
                        // SAFETY: idx < lw_sp <= lw_slots.len()（lw_sp 仅在 resize 后推进）。
                        return unsafe {
                            match self.lw_slots.get_unchecked(idx) {
                                StackVal::Int(n) => {
                                    self.op_push_int(*n);
                                    HotFlow::Cont
                                }
                                other => {
                                    self.op_push(other.copy_imm());
                                    HotFlow::Cont
                                }
                            }
                        };
                    }
                    self.op_push(StackVal::Empty);
                } else {
                    self.op_push(self.load_fast_sv(arg as usize));
                }
                HotFlow::Cont
            }
            H_STORE_FAST => {
                self.pc = pc + 1;
                let slot = arg as usize;
                if let Err(e) = self.reject_const_fast_store(slot) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                let v = self.pop_hot();
                self.store_fast_sv(slot, v);
                HotFlow::Cont
            }
            H_LOAD_FAST_SUB_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                // 快路径：lw_depth > 0 且槽为 Int → 就地减法无溢出检查。
                if self.lw_depth != 0 {
                    let idx = self.lw_base + slot;
                    if idx < self.lw_sp {
                        // SAFETY: idx < lw_sp <= lw_slots.len()。
                        if let StackVal::Int(n) = unsafe { self.lw_slots.get_unchecked(idx) } {
                            self.pc = pc + 1;
                            let (r, ov) = n.overflowing_sub(imm);
                            if ov {
                                // 溢出 → 慢路径 BigInt 提升。
                                let v = Value::Num(Num::Small(*n));
                                self.op_push(StackVal::from_value(v));
                                self.op_push_int(imm);
                                let b = self.op_pop();
                                let a = self.op_pop();
                                if let Err(e) = self.exec_sub_slow(a, b) {
                                    self.set_hot_error(e);
                                    return HotFlow::Fail;
                                }
                                HotFlow::Cont
                            } else {
                                self.op_push_int(r);
                                HotFlow::Cont
                            }
                        } else {
                            // 非 Int（Heap）→ 冷路径（pc 未推进，step 会处理）。
                            HotFlow::Cold
                        }
                    } else {
                        HotFlow::Cold
                    }
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_LE_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                if let Some(n) = self.lw_slot_int(slot) {
                    self.pc = pc + 1;
                    self.op_push_bool(n <= imm);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_LT_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                if let Some(n) = self.lw_slot_int(slot) {
                    self.pc = pc + 1;
                    self.op_push_bool(n < imm);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_GT_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                if let Some(n) = self.lw_slot_int(slot) {
                    self.pc = pc + 1;
                    self.op_push_bool(n > imm);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_EQ_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                if let Some(n) = self.lw_slot_int(slot) {
                    self.pc = pc + 1;
                    self.op_push_bool(n == imm);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_ADD_IMM_STORE => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                if let Some(n) = self.lw_slot_int(slot) {
                    let (r, ov) = n.overflowing_add(imm);
                    if !ov {
                        if let Err(e) = self.reject_const_fast_store(slot) {
                            self.set_hot_error(e);
                            return HotFlow::Fail;
                        }
                        self.pc = pc + 1;
                        // SAFETY: lw_slot_int above proved an existing Int;
                        // the const check and pc update do not change the frame.
                        unsafe { self.overwrite_lw_int(slot, r) };
                        return HotFlow::Cont;
                    }
                }
                HotFlow::Cold
            }
            H_LOAD_FAST_ADD_STORE => {
                let (dst, src) = crate::hot_code::decode_two_slots(arg);
                if let (Some(a), Some(b)) = (self.lw_slot_int(dst), self.lw_slot_int(src)) {
                    let (r, ov) = a.overflowing_add(b);
                    if !ov {
                        if let Err(e) = self.reject_const_fast_store(dst) {
                            self.set_hot_error(e);
                            return HotFlow::Fail;
                        }
                        self.pc = pc + 1;
                        // SAFETY: lw_slot_int(dst) above proved an existing Int;
                        // the const check and pc update do not change the frame.
                        unsafe { self.overwrite_lw_int(dst, r) };
                        return HotFlow::Cont;
                    }
                }
                HotFlow::Cold
            }
            H_LOAD_FAST_SQR_GT => {
                let (dslot, nslot) = crate::hot_code::decode_two_slots(arg);
                if let (Some(d), Some(n)) = (self.lw_slot_int(dslot), self.lw_slot_int(nslot)) {
                    self.pc = pc + 1;
                    let gt = match d.checked_mul(d) {
                        Some(sq) => sq > n,
                        None => (d as i128).saturating_mul(d as i128) > i128::from(n),
                    };
                    self.op_push_bool(gt);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_LOAD_FAST_MOD_EQ0 => {
                let (lhs, rhs) = crate::hot_code::decode_two_slots(arg);
                if let (Some(a), Some(b)) = (self.lw_slot_int(lhs), self.lw_slot_int(rhs)) {
                    if b == 0 {
                        self.set_hot_error(RuntimeError::zero_div_diag());
                        return HotFlow::Fail;
                    }
                    self.pc = pc + 1;
                    self.op_push_bool(a.wrapping_rem(b) == 0);
                    HotFlow::Cont
                } else {
                    HotFlow::Cold
                }
            }
            H_ADD_NUM => {
                self.pc = pc + 1;
                if self.binop_ints_inplace(|x, y| {
                    let (r, ov) = x.overflowing_add(y);
                    if ov { None } else { Some(r) }
                }) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                if let Err(e) = self.exec_add_slow(a, b) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_ADD_NUM_RET => {
                if !self.binop_ints_inplace(|x, y| x.checked_add(y)) {
                    return HotFlow::Cold;
                }
                self.pc = pc + 2;
                if let Some(ret_pc) = self.pop_fast_ret() {
                    // The result already occupies the caller's operand stack.
                    self.pop_lightweight_frame();
                    self.pc = ret_pc;
                    HotFlow::Cont
                } else {
                    let result = self.op_pop();
                    self.pending_ret = Some((false, result));
                    HotFlow::PendingRet
                }
            }
            H_SUB_NUM => {
                self.pc = pc + 1;
                if self.binop_ints_inplace(|x, y| {
                    let (r, ov) = x.overflowing_sub(y);
                    if ov { None } else { Some(r) }
                }) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                if let Err(e) = self.exec_sub_slow(a, b) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_MUL_NUM => {
                self.pc = pc + 1;
                if self.binop_ints_inplace(|x, y| {
                    let (r, ov) = x.overflowing_mul(y);
                    if ov { None } else { Some(r) }
                }) {
                    return HotFlow::Cont;
                }
                if let Err(e) = self.exec_mul_num() {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_DIV_NUM => {
                self.pc = pc + 1;
                if let Err(e) = self.exec_div_num() {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_MOD_NUM => {
                self.pc = pc + 1;
                // Int 快路径：除零时返回 None → 走慢路径报错；MIN % -1 特殊处理避免溢出 panic。
                if self.binop_ints_inplace(|x, y| {
                    if y == 0 {
                        None
                    } else if x == i64::MIN && y == -1 {
                        Some(0)
                    } else {
                        // Python-style：余数符号跟随除数（与 rem_num 一致）。
                        let mut r = x % y;
                        if r != 0 && ((r < 0) != (y < 0)) {
                            r += y;
                        }
                        Some(r)
                    }
                }) {
                    return HotFlow::Cont;
                }
                if let Err(e) = self.exec_mod_num() {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_LE => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x <= y) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                let av = a.to_value();
                let bv = b.to_value();
                let result = match (&av, &bv) {
                    (Value::Num(_), Value::Num(_)) | (Value::Text(_), Value::Text(_)) => {
                        compare_values(&av, &bv).map(|c| c != std::cmp::Ordering::Greater)
                    }
                    _ => self.dispatch_compare(&av, &bv, "__le__", |x, y| {
                        Ok(compare_values(x, y)? != std::cmp::Ordering::Greater)
                    }),
                };
                match result {
                    Ok(r) => {
                        self.op_push_bool(r);
                        HotFlow::Cont
                    }
                    Err(e) => {
                        self.set_hot_error(e);
                        HotFlow::Fail
                    }
                }
            }
            H_LT => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x < y) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                self.op_push(a);
                self.op_push(b);
                if let Err(e) = self.exec_cmp_num("__lt__", |c| c == std::cmp::Ordering::Less) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_GT => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x > y) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                self.op_push(a);
                self.op_push(b);
                if let Err(e) = self.exec_cmp_num("__gt__", |c| c == std::cmp::Ordering::Greater) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_GE => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x >= y) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                self.op_push(a);
                self.op_push(b);
                if let Err(e) = self.exec_cmp_num("__ge__", |c| c != std::cmp::Ordering::Less) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_EQ => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x == y) {
                    return HotFlow::Cont;
                }
                // 非 Int 就地比较：原实现 push 回再 exec_eq_num 会重复 pop，
                // 这里直接 pop 后走 dispatch_eq（保留 __eq__ 魔术语义）。
                let b = self.pop_hot();
                let a = self.pop_hot();
                let result = if let (StackVal::Int(x), StackVal::Int(y)) = (&a, &b) {
                    Ok(x == y)
                } else {
                    let av = a.to_value();
                    let bv = b.to_value();
                    self.dispatch_eq(&av, &bv)
                };
                match result {
                    Ok(r) => {
                        self.op_push(StackVal::Bool(r));
                        HotFlow::Cont
                    }
                    Err(e) => {
                        self.set_hot_error(e);
                        HotFlow::Fail
                    }
                }
            }
            H_NE => {
                self.pc = pc + 1;
                if self.cmp_ints_inplace(|x, y| x != y) {
                    return HotFlow::Cont;
                }
                let b = self.pop_hot();
                let a = self.pop_hot();
                let result = if let (StackVal::Int(x), StackVal::Int(y)) = (&a, &b) {
                    Ok(x != y)
                } else {
                    let av = a.to_value();
                    let bv = b.to_value();
                    self.dispatch_ne(&av, &bv)
                };
                match result {
                    Ok(r) => {
                        self.op_push(StackVal::Bool(r));
                        HotFlow::Cont
                    }
                    Err(e) => {
                        self.set_hot_error(e);
                        HotFlow::Fail
                    }
                }
            }
            H_GOTO => {
                self.pc = arg as usize;
                self.tick_budget();
                if self.pending_timeout {
                    self.pending_timeout = false;
                    let e = self.timeout_failure();
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                if self.jit.script_jit_hot && !self.jit.script_jit_attempted {
                    return HotFlow::ScriptOsr;
                }
                if self.jit.func_osr_pending.is_some()
                    && let Some(flow) = self.try_func_osr_at_loop_header()
                {
                    return flow;
                }
                HotFlow::Cont
            }
            H_LOOP_COUNTDOWN => {
                let sp = self.stack_sp;
                if sp > 0 {
                    // SAFETY: sp > 0 且 sp <= stack.len()，故 sp-1 合法。
                    if let StackVal::Int(n) = unsafe { self.stack.get_unchecked_mut(sp - 1) } {
                        if *n <= 0 {
                            self.stack_sp = sp - 1;
                            self.pc = arg as usize;
                        } else {
                            // wrapping：release 也曾开 overflow-checks；热循环避免检查开销。
                            *n = n.wrapping_sub(1);
                            self.pc = pc + 1;
                        }
                        return HotFlow::Cont;
                    }
                }
                // 非 Int（如 BigInt）走冷路径；勿推进 pc。
                HotFlow::Cold
            }
            H_GOTO_IF_NOT => {
                if matches!(self.stack.get(self.stack_sp.wrapping_sub(1)), Some(StackVal::Heap(value)) if uses_truth_protocol(value))
                {
                    return HotFlow::Cold;
                }
                // 常见：比较结果 Bool 在 TOS
                self.pc = pc + 1;
                let sp = self.stack_sp;
                if sp > 0 {
                    // SAFETY: sp > 0 且 sp <= stack.len()，故 sp-1 合法。
                    match unsafe { self.stack.get_unchecked(sp - 1) } {
                        StackVal::Bool(b) => {
                            self.stack_sp = sp - 1;
                            if !*b {
                                self.pc = arg as usize;
                            }
                            return HotFlow::Cont;
                        }
                        StackVal::Int(n) => {
                            self.stack_sp = sp - 1;
                            if *n == 0 {
                                self.pc = arg as usize;
                            }
                            return HotFlow::Cont;
                        }
                        _ => {}
                    }
                }
                let cond = self.pop_hot();
                let truthy = cond.is_truthy();
                if !truthy {
                    self.pc = arg as usize;
                }
                HotFlow::Cont
            }
            H_GOTO_IF_NOT_FAST_LT_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                let Some(value) = self.lw_slot_int(slot) else {
                    return HotFlow::Cold;
                };
                if value < imm {
                    self.pc = pc + 2;
                } else {
                    // Encoding guarantees a following slot containing the branch target.
                    self.pc = unsafe { *hot_args.get_unchecked(pc + 1) as usize };
                }
                HotFlow::Cont
            }
            H_GOTO_IF => {
                if matches!(self.stack.get(self.stack_sp.wrapping_sub(1)), Some(StackVal::Heap(value)) if uses_truth_protocol(value))
                {
                    return HotFlow::Cold;
                }
                self.pc = pc + 1;
                let sp = self.stack_sp;
                if sp > 0 {
                    // SAFETY: sp > 0 且 sp <= stack.len()，故 sp-1 合法。
                    match unsafe { self.stack.get_unchecked(sp - 1) } {
                        StackVal::Bool(b) => {
                            self.stack_sp = sp - 1;
                            if *b {
                                self.pc = arg as usize;
                            }
                            return HotFlow::Cont;
                        }
                        StackVal::Int(n) => {
                            self.stack_sp = sp - 1;
                            if *n != 0 {
                                self.pc = arg as usize;
                            }
                            return HotFlow::Cont;
                        }
                        _ => {}
                    }
                }
                let cond = self.pop_hot();
                let truthy = cond.is_truthy();
                if truthy {
                    self.pc = arg as usize;
                }
                HotFlow::Cont
            }
            H_LABEL => {
                self.pc = pc + 1;
                HotFlow::Cont
            }
            H_CALL_SELF => {
                let argc = arg as usize;
                if self.lw_depth != 0 {
                    self.pc = pc + 1;
                    if let Some(flow) = self.try_jit_self_call(argc, pc) {
                        return flow;
                    }
                    if argc == 1 {
                        self.call_self_lw1(self.lw_entry_pc);
                    } else {
                        self.call_self_lightweight(argc, self.lw_entry_pc, self.lw_frame_slots);
                    }
                } else {
                    let Some(func) = self.func_stack.last() else {
                        self.pc = pc + 1;
                        self.set_hot_error(RuntimeError::msg("CallSelf outside function"));
                        return HotFlow::Fail;
                    };
                    if !func.lightweight() || self.debug_active {
                        return HotFlow::Cold;
                    }
                    let entry_pc = func.entry_pc;
                    let frame_slots = func.frame_slots;
                    self.lw_entry_pc = entry_pc;
                    self.lw_frame_slots = frame_slots;
                    self.pc = pc + 1;
                    if let Some(flow) = self.try_jit_self_call(argc, pc) {
                        return flow;
                    }
                    if argc == 1 {
                        self.call_self_lw1(entry_pc);
                    } else {
                        self.call_self_lightweight(argc, entry_pc, frame_slots);
                    }
                }
                if self.hot_failed {
                    HotFlow::Fail
                } else {
                    HotFlow::Cont
                }
            }
            H_CALL_SELF_FAST_SUB_IMM => {
                let (slot, imm) = crate::hot_code::decode_slot_imm(arg);
                let Some(value) = self.lw_slot_int(slot) else {
                    return HotFlow::Cold;
                };
                let Some(value) = value.checked_sub(imm) else {
                    return HotFlow::Cold;
                };
                // 融合指令跨越 `LoadFastSubImm`（`pc`）与 `CallSelf`（`pc + 1`），
                // 调用返回地址是 `pc + 2`，因此传入 `pc + 1` 让回退物化还原正确 PC。
                self.pc = pc + 2;
                self.op_push(StackVal::Int(value));
                if let Some(flow) = self.try_jit_self_call(1, pc + 1) {
                    return flow;
                }
                // JIT 入口未采用：取回操作数栈上的实参，走解释器轻量快路径。
                let _ = self.pop_hot();
                self.call_self_lw1_int(self.lw_entry_pc, value);
                if self.hot_failed {
                    HotFlow::Fail
                } else {
                    HotFlow::Cont
                }
            }
            H_RET | H_RET_LEAVE => {
                let leave = op == H_RET_LEAVE;
                self.pc = pc + 1;
                if let Some(ret_pc) = self.pop_fast_ret() {
                    // 返回值已在操作数栈顶，轻量返回只需拆帧，禁止 pop/push。
                    self.pop_lightweight_frame();
                    self.pc = ret_pc;
                    HotFlow::Cont
                } else {
                    let result_sv = if self.stack_sp == 0 {
                        StackVal::Empty
                    } else {
                        self.op_pop()
                    };
                    self.pending_ret = Some((leave, result_sv));
                    HotFlow::PendingRet
                }
            }
            H_RET_FAST => {
                self.pc = pc + 1;
                if let Some(ret_pc) = self.pop_fast_ret() {
                    self.finish_lightweight_fast_return(arg as usize, ret_pc, None);
                    HotFlow::Cont
                } else {
                    let result_sv = self.load_fast_sv(arg as usize);
                    self.pending_ret = Some((false, result_sv));
                    HotFlow::PendingRet
                }
            }
            H_RET_FAST_IF_LT_IMM => {
                let (compare_slot, imm) = crate::hot_code::decode_slot_imm(arg);
                let Some(value) = self.lw_slot_int(compare_slot) else {
                    return HotFlow::Cold;
                };
                if value >= imm {
                    self.pc = pc + 3;
                    return HotFlow::Cont;
                }
                let return_slot = unsafe { *hot_args.get_unchecked(pc + 1) as usize };
                if let Some(ret_pc) = self.pop_fast_ret() {
                    let known_int = (return_slot == compare_slot).then_some(value);
                    self.finish_lightweight_fast_return(return_slot, ret_pc, known_int);
                    HotFlow::Cont
                } else {
                    let result = self.load_fast_sv(return_slot);
                    self.pending_ret = Some((false, result));
                    HotFlow::PendingRet
                }
            }
            H_ADD_TEXT => {
                self.pc = pc + 1;
                if let Err(e) = self.exec_add_text_text() {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_ADD_LIST => {
                self.pc = pc + 1;
                if let Err(e) = self.exec_add_list_list() {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_LOAD_GLOBAL => {
                self.pc = pc + 1;
                let idx = arg as usize;
                // Fast: top-level Small Int from parallel slot.
                if self.user_call_frames.is_empty() && idx < self.script_globals.len() {
                    // SAFETY: idx < script_globals.len().
                    if let Value::Num(Num::Small(n)) =
                        unsafe { self.script_globals.get_unchecked(idx) }
                    {
                        self.op_push_int(*n);
                        return HotFlow::Cont;
                    }
                }
                self.dispatch_hot_load_global_slow(idx)
            }
            H_STORE_GLOBAL => {
                self.pc = pc + 1;
                let idx = arg as usize;
                let v = self.pop_hot();
                // Fast: top-level Int into parallel slot (M:1 dirty bit; no SharedMap lock).
                if self.user_call_frames.is_empty()
                    && !self.has_const_names
                    && !self.has_pending_const
                    && idx < self.script_globals.len()
                    && self
                        .script_global_names
                        .get(idx)
                        .is_some_and(|n| !n.is_empty())
                    && let StackVal::Int(n) = v
                {
                    // SAFETY: idx < script_globals.len(); name non-empty checked above.
                    unsafe {
                        *self.script_globals.get_unchecked_mut(idx) = Value::Num(Num::Small(n));
                    }
                    if self.mn_parallel {
                        return self.dispatch_hot_store_global_mn(idx, n);
                    }
                    self.sync_local_fn_hot(idx, &Value::Num(Num::Small(n)));
                    self.script_globals_map_dirty = true;
                    return HotFlow::Cont;
                }
                if let Err(e) = self.exec_store_global(idx, v.into_value()) {
                    self.set_hot_error(e);
                    return HotFlow::Fail;
                }
                HotFlow::Cont
            }
            H_CALL => self.dispatch_hot_call(pc, arg as usize),
            H_CALL_GLOBAL => {
                let (global_idx, argc_i) = crate::hot_code::decode_slot_imm(arg);
                self.dispatch_hot_call_global(pc, global_idx, argc_i as usize)
            }
            // Keep the original 0..=42 dispatch table intact. Extension
            // instructions enter through its existing out-of-range branch;
            // ordinary cold instructions still return without an extra call.
            _ => {
                if op == H_COLD {
                    HotFlow::Cold
                } else {
                    // SAFETY: the outer loop retains both array owners;
                    // validated HotCode proves pc and every fused span.
                    unsafe { self.dispatch_integer_fusion(ops.as_ptr(), hot_args.as_ptr(), pc) }
                }
            }
        }
    }

    /// Call / CallGlobal 体较大；`inline(never)` 避免撑爆热分派 I-cache。
    #[inline(never)]
    pub(super) fn dispatch_hot_call(&mut self, pc: usize, argc: usize) -> HotFlow {
        if self.debug_active {
            return HotFlow::Cold;
        }
        // 栈顶为 callee，其下为 argc 个参数（最后一参最靠近顶）。
        if self.stack_sp < argc + 1 {
            self.set_hot_error(RuntimeError::msg("stack underflow"));
            return HotFlow::Fail;
        }
        let callee_idx = self.stack_sp - 1;
        // SAFETY: callee_idx < stack_sp <= stack.len()。
        let is_lw = unsafe {
            match self.stack.get_unchecked(callee_idx) {
                StackVal::Func(f) => Self::func_is_hot_callable(f, argc),
                StackVal::Heap(v) => match v.as_ref() {
                    Value::Function(f) => Self::func_is_hot_callable(f, argc),
                    _ => false,
                },
                _ => false,
            }
        };
        if !is_lw {
            return HotFlow::Cold;
        }
        self.pc = pc + 1;
        let func = match self.pop_hot() {
            StackVal::Func(f) => f,
            StackVal::Heap(b) => {
                if let Value::Function(f) = *b {
                    f
                } else {
                    self.set_hot_error(RuntimeError::msg("internal: H_CALL lightweight mismatch"));
                    return HotFlow::Fail;
                }
            }
            _ => {
                self.set_hot_error(RuntimeError::msg("internal: H_CALL lightweight mismatch"));
                return HotFlow::Fail;
            }
        };
        if self.try_elide_ret_fast_call(&func, argc) {
            return HotFlow::Cont;
        }
        if let Some(flow) = self.try_jit_light_call(&func, argc, pc) {
            return flow;
        }
        if let Err(e) = self.setup_lightweight_user_call_stack(func, argc) {
            self.set_hot_error(e);
            return HotFlow::Fail;
        }
        HotFlow::Switched
    }

    #[inline(never)]
    pub(super) fn dispatch_hot_call_global(
        &mut self,
        pc: usize,
        global_idx: usize,
        argc: usize,
    ) -> HotFlow {
        if self.debug_active {
            return HotFlow::Cold;
        }
        if self.stack_sp < argc {
            self.set_hot_error(RuntimeError::msg("stack underflow"));
            return HotFlow::Fail;
        }
        if let Some(Some(f)) = self.local_fn_hot.get(global_idx)
            && Self::func_is_hot_callable(f, argc)
        {
            let func = f.clone();
            self.pc = pc + 1;
            if self.try_elide_ret_fast_call(&func, argc) {
                return HotFlow::Cont;
            }
            if let Some(flow) = self.try_jit_light_call(&func, argc, pc) {
                return flow;
            }
            if let Err(e) = self.setup_lightweight_user_call_stack(func, argc) {
                self.set_hot_error(e);
                return HotFlow::Fail;
            }
            return HotFlow::Switched;
        }
        let func = match self.resolve_global_function_hot(global_idx) {
            Ok(Some(f)) if Self::func_is_hot_callable(&f, argc) => f,
            Ok(Some(_) | None) => return HotFlow::Cold,
            Err(e) => {
                self.set_hot_error(e);
                return HotFlow::Fail;
            }
        };
        self.pc = pc + 1;
        // `return x` / `RetFast(0)` 单指令体：就地整理参数栈，不切代码。
        if self.try_elide_ret_fast_call(&func, argc) {
            return HotFlow::Cont;
        }
        if let Some(flow) = self.try_jit_light_call(&func, argc, pc) {
            return flow;
        }
        if let Err(e) = self.setup_lightweight_user_call_stack(func, argc) {
            self.set_hot_error(e);
            return HotFlow::Fail;
        }
        HotFlow::Switched
    }

    #[inline(never)]
    pub(super) fn dispatch_hot_load_global_slow(&mut self, idx: usize) -> HotFlow {
        let aligned = self.user_call_frames.is_empty()
            || self.active_module_global_env().is_none_or(|env| {
                !env.finalized && env.global_names.get(idx) == self.script_global_names.get(idx)
            });
        if aligned && idx < self.script_globals.len() {
            // SAFETY: idx < len
            let sv = match unsafe { self.script_globals.get_unchecked(idx) } {
                Value::None => {
                    return match self.load_script_global(idx) {
                        Ok(v) => {
                            self.op_push(StackVal::from_value(v));
                            HotFlow::Cont
                        }
                        Err(e) => {
                            self.set_hot_error(e);
                            HotFlow::Fail
                        }
                    };
                }
                Value::Bool(b) => StackVal::Bool(*b),
                Value::Function(f) => StackVal::Func(f.clone()),
                Value::Cell(c) => StackVal::from_value(c.borrow().clone()),
                other => StackVal::from_value(other.clone()),
            };
            self.op_push(sv);
            return HotFlow::Cont;
        }
        match self.load_script_global(idx) {
            Ok(v) => {
                self.op_push(StackVal::from_value(v));
                HotFlow::Cont
            }
            Err(e) => {
                self.set_hot_error(e);
                HotFlow::Fail
            }
        }
    }

    #[inline(never)]
    pub(super) fn dispatch_hot_store_global_mn(&mut self, idx: usize, n: i64) -> HotFlow {
        let num = Value::Num(Num::Small(n));
        let Some(name) = self.script_global_names.get(idx) else {
            self.set_hot_error(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) out of range for script global table (len {})",
                self.script_global_names.len()
            )));
            return HotFlow::Fail;
        };
        if name.is_empty() {
            self.set_hot_error(RuntimeError::msg(format!(
                "internal: StoreGlobal({idx}) resolves to empty global name"
            )));
            return HotFlow::Fail;
        }
        let name = name.clone();
        if idx < self.script_globals.len() {
            self.script_globals[idx] = num.clone();
        }
        // 先写 SharedMap 再递增 `global_write_seq`（见 `store_script_global_top`）。
        if !self.globals.set_inplace(name.as_str(), num.clone()) {
            self.globals.insert(name, num.clone());
        }
        self.sync_local_fn_hot(idx, &num);
        HotFlow::Cont
    }

    #[inline(always)]
    pub(super) fn func_is_hot_callable(f: &FunctionObject, argc: usize) -> bool {
        // 构造/闭包捕获时已缓存；热路径一次 u16 比较。
        (f.hot_call_argc as usize) == argc
    }

    /// 体为单条 `RetFast(slot)` 时：把栈上参数收成返回值，跳过调用帧。
    #[inline(always)]
    pub(super) fn try_elide_ret_fast_call(&mut self, func: &FunctionObject, argc: usize) -> bool {
        use crate::hot_code::H_RET_FAST;
        let ops = func.hot.ops.as_ref();
        let imms = func.hot.args.as_ref();
        if ops.len() != 1 || imms.len() != 1 || ops[0] != H_RET_FAST {
            return false;
        }
        let slot = imms[0] as usize;
        if slot >= argc || self.stack_sp < argc {
            return false;
        }
        let base = self.stack_sp - argc;
        // SAFETY: base+slot < stack_sp <= stack.len()。
        let result = unsafe { self.stack.get_unchecked(base + slot).copy_imm() };
        for i in base..self.stack_sp {
            // SAFETY: i < stack_sp <= len。
            unsafe {
                *self.stack.get_unchecked_mut(i) = StackVal::Empty;
            }
        }
        self.stack_sp = base;
        self.op_push(result);
        true
    }

    /// 热路径解析全局函数：顶层走平行槽，避免 `SharedMap`。
    #[inline(always)]
    pub(super) fn resolve_global_function_hot(
        &self,
        idx: usize,
    ) -> Result<Option<Arc<FunctionObject>>> {
        if self.user_call_frames.is_empty() && idx < self.script_globals.len() {
            // SAFETY: idx 已界检。
            return Ok(match unsafe { self.script_globals.get_unchecked(idx) } {
                Value::Function(f) => Some(f.clone()),
                Value::Cell(c) => match &*c.borrow() {
                    Value::Function(f) => Some(f.clone()),
                    _ => None,
                },
                _ => None,
            });
        }
        match self.load_script_global(idx)? {
            Value::Function(f) => Ok(Some(f)),
            _ => Ok(None),
        }
    }

    #[inline(always)]
    pub(super) fn call_self_lw1(&mut self, entry_pc: usize) {
        let value = self.pop_hot();
        self.call_self_lw1_value(entry_pc, value);
    }

    #[inline(always)]
    pub(super) fn call_self_lw1_value(&mut self, entry_pc: usize, value: StackVal) {
        if self.lw_depth >= self.cached_max_depth {
            self.set_hot_error(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
            return;
        }
        self.note_jit_call_current();
        self.push_fast_ret(self.pc);
        let base = self.lw_sp;
        self.push_lw_base(base);
        self.lw_base = base;
        self.lw_depth += 1;
        if base >= self.lw_slots.len() {
            self.lw_slots.resize(base + 1, StackVal::Empty);
        }
        self.lw_slots[base] = value;
        self.lw_sp = base + 1;
        self.pc = entry_pc;
    }

    /// Integer-specialized one-argument self call used by fused arithmetic
    /// opcodes. Keeping the payload as an i64 avoids constructing and then
    /// moving/dropping a general StackVal on every recursive edge.
    #[inline(always)]
    pub(super) fn call_self_lw1_int(&mut self, entry_pc: usize, value: i64) {
        if self.lw_depth >= self.cached_max_depth {
            self.set_hot_error(RuntimeError::recursion_err(
                "maximum recursion depth exceeded",
            ));
            return;
        }
        self.note_jit_call_current();
        self.push_fast_ret(self.pc);
        let base = self.lw_sp;
        self.push_lw_base(base);
        self.lw_base = base;
        self.lw_depth += 1;
        if base >= self.lw_slots.len() {
            self.lw_slots.resize(base + 1, StackVal::Empty);
        }
        // SAFETY: the resize above guarantees base < len.
        unsafe {
            *self.lw_slots.get_unchecked_mut(base) = StackVal::Int(value);
        }
        self.lw_sp = base + 1;
        self.pc = entry_pc;
    }
}
