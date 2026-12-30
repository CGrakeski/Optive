//! Cranelift T1 baseline JIT 后端（M2）：把 [`JitIr`] 编译为 native 函数。
//!
//! 调用约定：`extern "C" fn(ctx: *mut JitCtx, depth_kind: u64, args...) -> u64`，
//! 返回值为结果 `JitVal`，回退解释器时返回 [`JIT_BAIL`]。`depth_kind` 高 61 位为
//! 本帧下标、低 3 位为入口类型；形参与返回值直接走 ABI 寄存器，热路径不读写
//! 影子帧内存。
//!
//! 运行时内存布局完全由 [`JitCtx`] 描述，只在回退路径写入：
//! - 每个 native 帧的影子局部槽位于 `ctx.frames + depth * frame_stride`；
//! - 回退快照（操作数栈 / PC / 调用实参数 / 函数记录）按帧下标写入
//!   `ctx.stacks` / `ctx.pcs` / `ctx.lens` / `ctx.argcs` / `ctx.funcs`，
//!   父帧收到子帧回退时写自己的记录后继续向上返回，宿主据此物化解释器帧链。
//!
//! 编译产物在整个进程生命周期内有效（`JITModule` 故意不释放），因此存入共享
//! `JitFunction` 的入口指针可跨 worker / 多 `Vm` 复用。

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block as ClBlock, BlockArg, FuncRef, InstBuilder, MemFlagsData, SigRef, Value, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module};

use super::ir::{BailoutId, CmpOp, IntOp, IrInst, JitIr, RuntimeSymbol, VReg};
use super::runtime::{
    SYM_RT_BINARY, SYM_RT_LOAD_GLOBAL, SYM_RT_RESOLVE_CALL, SYM_RT_STORE_GLOBAL, SYM_RT_UNARY,
    SYM_SAFEPOINT, jit_rt_binary, jit_rt_load_global, jit_rt_resolve_call, jit_rt_safepoint,
    jit_rt_store_global, jit_rt_unary,
};
use super::values::{
    JIT_BAIL, JIT_CALL_IC_SIZE, JIT_FALSE, JIT_FRAME_SELF, JIT_INT_MAX, JIT_INT_MIN, JIT_NONE,
    JIT_TRUE, JitCtx, JitEntryRaw, MAX_JIT_PARAMS, encode_bool, encode_int,
};

/// 已编译的 T1 函数及其帧布局元数据（存于 `JitFunction`，全进程共享）。
pub struct CompiledFunction {
    /// 进程内唯一编译 ID（native 帧记录与宿主函数表使用）。
    pub func_id: u64,
    /// native 入口原始地址（按 `param_count` 个形参的 C ABI 调用）。
    pub entry: JitEntryRaw,
    /// 影子局部槽数。
    pub frame_slots: u32,
    /// 解释器轻量帧槽位数（`frame_slots.max(param_count)`）。
    pub lw_slots: u32,
    /// 单帧影子槽位总数（局部槽 + 溢出槽）。
    pub total_slots: u32,
    /// 回退操作数栈缓冲跨度（最大栈深）。
    pub max_stack: u32,
    /// 形参个数。
    pub param_count: usize,
    /// 供诊断 / trace 使用的 IR。
    pub ir: Arc<JitIr>,
}

impl std::fmt::Debug for CompiledFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledFunction")
            .field("name", &self.ir.name)
            .field("frame_slots", &self.frame_slots)
            .field("total_slots", &self.total_slots)
            .field("max_stack", &self.max_stack)
            .finish()
    }
}

static COMPILE_COUNTER: AtomicU64 = AtomicU64::new(0);
/// 所有已编译函数 `total_slots` 的全局最大值（统一影子帧跨度）。
static MAX_FRAME_STRIDE: AtomicU32 = AtomicU32::new(1);
/// 所有已编译函数 `max_stack` 的全局最大值（统一回退栈跨度）。
static MAX_STACK_STRIDE: AtomicU32 = AtomicU32::new(1);

/// 当前统一影子帧槽位跨度。
#[must_use]
pub fn frame_stride_limit() -> u32 {
    MAX_FRAME_STRIDE.load(Ordering::Acquire).max(1)
}

/// 当前统一回退操作数栈跨度。
#[must_use]
pub fn stack_stride_limit() -> u32 {
    MAX_STACK_STRIDE.load(Ordering::Acquire).max(1)
}

/// 把 `ir` 编译为 native 代码；失败返回错误描述（调用方把函数标为不支持）。
pub fn compile_ir(ir: Arc<JitIr>) -> Result<CompiledFunction, String> {
    ir.validate().map_err(|e| format!("ir invalid: {e}"))?;
    if std::env::var_os("OPTIVE_JIT_DUMP_IR").is_some() {
        eprintln!("{ir}");
    }

    let mut flag_builder = settings::builder();
    flag_builder
        .set("opt_level", "speed")
        .map_err(|e| e.to_string())?;
    // IR 在进入后端前已经 validate；Cranelift verifier 只在调试构建保留，
    // release 下关闭以降低热点编译延迟（compile_ns）。
    flag_builder
        .set(
            "enable_verifier",
            if cfg!(debug_assertions) {
                "true"
            } else {
                "false"
            },
        )
        .map_err(|e| e.to_string())?;
    let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| e.to_string())?;
    let call_conv = isa.default_call_conv();

    let mut jit_builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
    jit_builder.symbol(
        SYM_RT_BINARY,
        jit_rt_binary as *const () as usize as *const u8,
    );
    jit_builder.symbol(
        SYM_RT_UNARY,
        jit_rt_unary as *const () as usize as *const u8,
    );
    jit_builder.symbol(
        SYM_SAFEPOINT,
        jit_rt_safepoint as *const () as usize as *const u8,
    );
    jit_builder.symbol(
        SYM_RT_LOAD_GLOBAL,
        jit_rt_load_global as *const () as usize as *const u8,
    );
    jit_builder.symbol(
        SYM_RT_STORE_GLOBAL,
        jit_rt_store_global as *const () as usize as *const u8,
    );
    jit_builder.symbol(
        SYM_RT_RESOLVE_CALL,
        jit_rt_resolve_call as *const () as usize as *const u8,
    );
    let mut module = JITModule::new(jit_builder);

    let param_count = ir.param_count;
    if param_count > MAX_JIT_PARAMS {
        return Err(format!(
            "too many params for JIT call ABI: {param_count} > {MAX_JIT_PARAMS}"
        ));
    }
    let mut sig = module.make_signature();
    sig.call_conv = call_conv;
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I64));
    for _ in 0..param_count {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let seq = COMPILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let symbol = format!("optive_jit_{}_{}", sanitize(&ir.name), seq);
    let func_id = module
        .declare_function(&symbol, Linkage::Export, &sig)
        .map_err(|e| format!("declare function: {e}"))?;

    let import_id = |module: &mut JITModule, name: &str, params: usize| -> Result<_, String> {
        let mut s = module.make_signature();
        s.call_conv = call_conv;
        for _ in 0..params {
            s.params.push(AbiParam::new(types::I64));
        }
        s.returns.push(AbiParam::new(types::I64));
        module
            .declare_function(name, Linkage::Import, &s)
            .map_err(|e| format!("declare import {name}: {e}"))
    };
    let rt_binary_id = import_id(&mut module, SYM_RT_BINARY, 4)?;
    let rt_unary_id = import_id(&mut module, SYM_RT_UNARY, 3)?;
    let safepoint_id = import_id(&mut module, SYM_SAFEPOINT, 2)?;
    let load_global_id = import_id(&mut module, SYM_RT_LOAD_GLOBAL, 4)?;
    let store_global_id = import_id(&mut module, SYM_RT_STORE_GLOBAL, 4)?;
    let resolve_call_id = import_id(&mut module, SYM_RT_RESOLVE_CALL, 5)?;

    let mut ctx = module.make_context();
    ctx.func.signature = sig.clone();
    // `CallGlobal` 的间接调用签名按实参个数（0..=MAX_JIT_PARAMS）各准备一份；
    // 自递归直接使用本函数已声明的 `self_ref` 签名。
    let mut call_sigs = Vec::with_capacity(MAX_JIT_PARAMS + 1);
    for argc in 0..=MAX_JIT_PARAMS {
        let mut s = module.make_signature();
        s.call_conv = call_conv;
        s.params.push(AbiParam::new(types::I64));
        s.params.push(AbiParam::new(types::I64));
        for _ in 0..argc {
            s.params.push(AbiParam::new(types::I64));
        }
        s.returns.push(AbiParam::new(types::I64));
        call_sigs.push(ctx.func.import_signature(s));
    }
    let frontend_config = module.isa().frontend_config();
    let self_ref = module.declare_func_in_func(func_id, &mut ctx.func);
    let rt_binary_ref = module.declare_func_in_func(rt_binary_id, &mut ctx.func);
    let rt_unary_ref = module.declare_func_in_func(rt_unary_id, &mut ctx.func);
    let safepoint_ref = module.declare_func_in_func(safepoint_id, &mut ctx.func);
    let load_global_ref = module.declare_func_in_func(load_global_id, &mut ctx.func);
    let store_global_ref = module.declare_func_in_func(store_global_id, &mut ctx.func);
    let resolve_call_ref = module.declare_func_in_func(resolve_call_id, &mut ctx.func);

    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let bcx = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let mut emitter = Emitter::new(
            bcx,
            &ir,
            seq,
            self_ref,
            rt_binary_ref,
            rt_unary_ref,
            safepoint_ref,
            load_global_ref,
            store_global_ref,
            resolve_call_ref,
            call_sigs,
        );
        emitter.build().map_err(|e| format!("build: {e}"))?;
        let mut bcx = emitter.into_builder();
        bcx.seal_all_blocks();
        bcx.finalize(frontend_config);
    }

    module
        .define_function(func_id, &mut ctx)
        .map_err(|e| format!("define function: {e:?}"))?;
    module.clear_context(&mut ctx);
    module
        .finalize_definitions()
        .map_err(|e| format!("finalize: {e}"))?;
    let code_ptr = module.get_finalized_function(func_id);
    let entry: JitEntryRaw = code_ptr as usize;
    // JIT 代码在进程生命周期内有效：故意泄漏模块以保留可执行内存映射与符号表。
    std::mem::forget(module);

    let total_slots = ir.total_slots();
    let max_stack = ir.max_stack;
    MAX_FRAME_STRIDE.fetch_max(total_slots, Ordering::AcqRel);
    MAX_STACK_STRIDE.fetch_max(max_stack, Ordering::AcqRel);
    Ok(CompiledFunction {
        func_id: seq,
        entry,
        frame_slots: ir.frame_slots,
        lw_slots: ir.lw_slots(),
        total_slots,
        max_stack,
        param_count: ir.param_count,
        ir,
    })
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(24)
        .collect()
}

struct Emitter<'a, 'b> {
    bcx: FunctionBuilder<'b>,
    ir: &'a JitIr,
    func_id: u64,
    self_ref: FuncRef,
    rt_binary: FuncRef,
    rt_unary: FuncRef,
    safepoint: FuncRef,
    load_global: FuncRef,
    store_global: FuncRef,
    resolve_call: FuncRef,
    call_sigs: Vec<SigRef>,
    ctx_ptr: Value,
    /// 本帧入口类型（`JIT_FRAME_*`，低 3 位），回退写 `funcs` 记录时使用。
    entry_kind: Value,
    /// 本帧在本次 native 调用链中的下标（`depth_kind >> 3`）。
    my_idx: Value,
    /// `ctx.frames + my_idx * frame_stride` 的字节地址。
    slots_base: Value,
    /// `ctx.stacks + my_idx * stack_stride` 的字节地址。
    stacks_base: Value,
    /// 是否在序言预先计算影子基址：含循环（safepoint）的函数在序言统一计算，
    /// 避免循环体各回退块重复展开地址运算；无循环的短函数（如递归）按需计算，
    /// 热调用序言不触碰影子内存。
    eager_bases: bool,
    vregs: HashMap<VReg, Value>,
    /// 每个影子槽对应一个 Cranelift 变量，由前端 SSA 构造插入块参数，
    /// 避免跨块/跨循环把局部变量与操作数栈溢出槽反复读写内存。
    vars: Vec<Variable>,
    /// 每帧 safepoint 倒计时变量（不再占用影子内存）。
    tick_var: Variable,
}

fn load_field(bcx: &mut FunctionBuilder<'_>, base: Value, offset: i32) -> Value {
    bcx.ins()
        .load(types::I64, MemFlagsData::trusted(), base, offset)
}

fn store_field(bcx: &mut FunctionBuilder<'_>, base: Value, offset: i32, value: Value) {
    bcx.ins()
        .store(MemFlagsData::trusted(), value, base, offset);
}

impl<'a, 'b> Emitter<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        mut bcx: FunctionBuilder<'b>,
        ir: &'a JitIr,
        func_id: u64,
        self_ref: FuncRef,
        rt_binary: FuncRef,
        rt_unary: FuncRef,
        safepoint: FuncRef,
        load_global: FuncRef,
        store_global: FuncRef,
        resolve_call: FuncRef,
        call_sigs: Vec<SigRef>,
    ) -> Self {
        let vars = (0..ir.total_slots())
            .map(|_| bcx.declare_var(types::I64))
            .collect();
        let tick_var = bcx.declare_var(types::I64);
        let eager_bases = ir.blocks.iter().any(|block| {
            block
                .insts
                .iter()
                .any(|inst| matches!(inst, IrInst::Safepoint { .. }))
        });
        Self {
            bcx,
            ir,
            func_id,
            self_ref,
            rt_binary,
            rt_unary,
            safepoint,
            load_global,
            store_global,
            resolve_call,
            call_sigs,
            ctx_ptr: Value::from_u32(0),
            my_idx: Value::from_u32(0),
            entry_kind: Value::from_u32(0),
            slots_base: Value::from_u32(0),
            stacks_base: Value::from_u32(0),
            eager_bases,
            vregs: HashMap::new(),
            vars,
            tick_var,
        }
    }

    /// 结束借用，取回 builder 以便封块与 finalize。
    fn into_builder(self) -> FunctionBuilder<'b> {
        self.bcx
    }

    fn build(&mut self) -> Result<(), String> {
        let cl_blocks: Vec<ClBlock> = (0..self.ir.blocks.len())
            .map(|_| self.bcx.create_block())
            .collect();

        // 独立序言块：函数参数、帧下标与槽位基址。IR 的 `bb0` 是普通块，
        // 这样循环回边跳回 `bb0` 时不会重新执行序言。
        let prologue = self.bcx.create_block();
        self.bcx.append_block_params_for_function_params(prologue);
        self.bcx.switch_to_block(prologue);
        let prologue_params: Vec<Value> = self.bcx.block_params(prologue).to_vec();
        let ctx_ptr = prologue_params[0];
        let depth_kind = prologue_params[1];
        self.ctx_ptr = ctx_ptr;
        // `depth_kind = (帧下标 << 3) | 入口类型` 由调用方寄存器传入，
        // 热路径不再读写 `ctx.depth` / `ctx.funcs`。
        let kind = self.bcx.ins().band_imm_s(depth_kind, 7);
        self.entry_kind = kind;
        self.my_idx = self.bcx.ins().ushr_imm_s(depth_kind, 3);
        if self.eager_bases {
            let (slots_base, stacks_base) = self.compute_frame_bases();
            self.slots_base = slots_base;
            self.stacks_base = stacks_base;
        }
        // 所有影子槽变量默认 none（SSA 常量，不产生运行时指令）；形参来自 ABI
        // 寄存器，OSR 预填槽从影子内存读取。回退时才把变量同步回影子内存。
        let none = self.bcx.ins().iconst(types::I64, JIT_NONE as i64);
        self.bcx.def_var(self.tick_var, none);
        for index in 0..self.vars.len() {
            let var = self.vars[index];
            self.bcx.def_var(var, none);
        }
        let param_slots = self.ir.param_count.min(self.ir.frame_slots as usize);
        for slot in 0..param_slots {
            let value = prologue_params[2 + slot];
            let var = self.vars[slot];
            self.bcx.def_var(var, value);
        }
        if !self.ir.entry_slots.is_empty() {
            let slots_base = if self.eager_bases {
                self.slots_base
            } else {
                self.compute_frame_bases().0
            };
            let entry_slots = self.ir.entry_slots.clone();
            for slot in entry_slots {
                let Some(&var) = self.vars.get(slot as usize) else {
                    continue;
                };
                let addr = self.bcx.ins().iadd_imm_s(slots_base, i64::from(slot) * 8);
                let value = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), addr, 0);
                self.bcx.def_var(var, value);
            }
        }
        self.bcx.ins().jump(cl_blocks[0], &[]);

        for (index, block) in self.ir.blocks.iter().enumerate() {
            self.bcx.switch_to_block(cl_blocks[index]);
            self.vregs.clear();
            for inst in &block.insts {
                self.lower_inst(inst)?;
            }
            self.lower_terminator(&block.terminator, &cl_blocks)?;
        }
        Ok(())
    }

    fn vreg(&self, reg: VReg) -> Result<Value, String> {
        self.vregs
            .get(&reg)
            .copied()
            .ok_or_else(|| format!("vreg {reg} used before def in block"))
    }

    fn iconst(&mut self, value: u64) -> Value {
        self.bcx.ins().iconst(types::I64, value as i64)
    }

    fn load_slot(&mut self, slot: u32) -> Value {
        match self.vars.get(slot as usize).copied() {
            Some(var) => self.bcx.use_var(var),
            None => self.iconst(JIT_NONE),
        }
    }

    /// `%` / `/` 的内联整数快路径：两边都是内联整数且除数非零时纯 native 计算；
    /// 其余情形（含除零、非整商、结果超出 63 位内联范围）落入慢路径 helper。
    /// 慢路径 helper 返回 `JIT_BAIL` 时仍按原回退点回退解释器。
    fn lower_inline_int_runtime(
        &mut self,
        symbol: RuntimeSymbol,
        a: Value,
        b: Value,
        on_fail: BailoutId,
    ) -> Result<Value, String> {
        let fast = self.bcx.create_block();
        let slow = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);

        // 两操作数都是内联整数 <=> 两者低位都为 1 <=> `(a & b & 1) != 0`。
        let low = self.bcx.ins().band(a, b);
        let low = self.bcx.ins().band_imm_s(low, 1);
        let both_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
        let y = self.bcx.ins().sshr_imm_s(b, 1);
        let y_nonzero = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, y, 0);
        let fast_ok = self.bcx.ins().band(both_int, y_nonzero);
        self.bcx.ins().brif(fast_ok, fast, &[], slow, &[]);

        self.bcx.switch_to_block(fast);
        let x = self.bcx.ins().sshr_imm_s(a, 1);
        match symbol {
            RuntimeSymbol::Mod => {
                let r = self.bcx.ins().srem(x, y);
                // Python 风格余数：余数符号跟随除数。
                let r_neg = self.bcx.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let y_neg = self.bcx.ins().icmp_imm_s(IntCC::SignedLessThan, y, 0);
                let signs_differ = self.bcx.ins().icmp(IntCC::NotEqual, r_neg, y_neg);
                let r_nonzero = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, r, 0);
                let adjust = self.bcx.ins().band(r_nonzero, signs_differ);
                let adjusted = self.bcx.ins().iadd(r, y);
                let value = self.bcx.ins().select(adjust, adjusted, r);
                let shifted = self.bcx.ins().ishl_imm_s(value, 1);
                let tagged = self.bcx.ins().bor_imm_s(shifted, 1);
                self.bcx.ins().jump(join, &[BlockArg::Value(tagged)]);
            }
            RuntimeSymbol::Div => {
                let q = self.bcx.ins().sdiv(x, y);
                let back = self.bcx.ins().imul(q, y);
                let exact = self.bcx.ins().icmp(IntCC::Equal, back, x);
                let ge_min =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, q, JIT_INT_MIN);
                let le_max =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::SignedLessThanOrEqual, q, JIT_INT_MAX);
                let in_range = self.bcx.ins().band(ge_min, le_max);
                let exact_ok = self.bcx.ins().band(exact, in_range);
                let shifted = self.bcx.ins().ishl_imm_s(q, 1);
                let tagged = self.bcx.ins().bor_imm_s(shifted, 1);
                self.bcx
                    .ins()
                    .brif(exact_ok, join, &[BlockArg::Value(tagged)], slow, &[]);
            }
            _ => unreachable!("inline fast path only handles % and /"),
        }

        self.bcx.switch_to_block(slow);
        let ctx = self.ctx_ptr;
        let sym = self.iconst(symbol as u64);
        let call = self.bcx.ins().call(self.rt_binary, &[ctx, sym, a, b]);
        let result = self.bcx.inst_results(call)[0];
        let is_bail = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
        let bail_block = self.bcx.create_block();
        let after = self.bcx.create_block();
        self.bcx.ins().brif(is_bail, bail_block, &[], after, &[]);
        self.bcx.switch_to_block(bail_block);
        self.emit_bail_body(on_fail, None)?;
        self.bcx.switch_to_block(after);
        self.bcx.ins().jump(join, &[BlockArg::Value(result)]);

        self.bcx.switch_to_block(join);
        Ok(self.bcx.block_params(join)[0])
    }

    /// 整数比较快路径：两侧都是内联整数时直接 `icmp` 并产出 tagged bool；
    /// 其余表示（有理数 / 文本 / 容器）仍走 helper 或按原回退点回解释器。
    fn lower_inline_int_compare(
        &mut self,
        symbol: RuntimeSymbol,
        a: Value,
        b: Value,
        on_fail: BailoutId,
    ) -> Result<Value, String> {
        let op = match symbol {
            RuntimeSymbol::Eq => CmpOp::Eq,
            RuntimeSymbol::Ne => CmpOp::Ne,
            RuntimeSymbol::Lt => CmpOp::Lt,
            RuntimeSymbol::Le => CmpOp::Le,
            RuntimeSymbol::Gt => CmpOp::Gt,
            RuntimeSymbol::Ge => CmpOp::Ge,
            _ => unreachable!("inline compare only handles comparisons"),
        };
        let fast = self.bcx.create_block();
        let slow = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);

        // 两操作数都是内联整数 <=> `(a & b & 1) != 0`。
        let low = self.bcx.ins().band(a, b);
        let low = self.bcx.ins().band_imm_s(low, 1);
        let both_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
        self.bcx.ins().brif(both_int, fast, &[], slow, &[]);

        self.bcx.switch_to_block(fast);
        let x = self.bcx.ins().sshr_imm_s(a, 1);
        let y = self.bcx.ins().sshr_imm_s(b, 1);
        let cc = match op {
            CmpOp::Eq => IntCC::Equal,
            CmpOp::Ne => IntCC::NotEqual,
            CmpOp::Lt => IntCC::SignedLessThan,
            CmpOp::Le => IntCC::SignedLessThanOrEqual,
            CmpOp::Gt => IntCC::SignedGreaterThan,
            CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
        };
        let bit = self.bcx.ins().icmp(cc, x, y);
        let ext = self.bcx.ins().uextend(types::I64, bit);
        let shifted = self.bcx.ins().ishl_imm_s(ext, 1);
        let tagged = self.bcx.ins().iadd_imm_s(shifted, 2);
        self.bcx.ins().jump(join, &[BlockArg::Value(tagged)]);

        self.bcx.switch_to_block(slow);
        let ctx = self.ctx_ptr;
        let sym = self.iconst(symbol as u64);
        let call = self.bcx.ins().call(self.rt_binary, &[ctx, sym, a, b]);
        let result = self.bcx.inst_results(call)[0];
        let is_bail = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
        let bail_block = self.bcx.create_block();
        let after = self.bcx.create_block();
        self.bcx.ins().brif(is_bail, bail_block, &[], after, &[]);
        self.bcx.switch_to_block(bail_block);
        self.emit_bail_body(on_fail, None)?;
        self.bcx.switch_to_block(after);
        self.bcx.ins().jump(join, &[BlockArg::Value(result)]);

        self.bcx.switch_to_block(join);
        Ok(self.bcx.block_params(join)[0])
    }

    /// 一元运算内联快路径：`-` / `~` / `!` / `not` 对内联值直接生成指令，
    /// 其余表示回落 `jit_rt_unary`，helper 返回 `JIT_BAIL` 时按原回退点 bail。
    fn lower_inline_int_unary(
        &mut self,
        symbol: RuntimeSymbol,
        a: Value,
        on_fail: BailoutId,
    ) -> Result<Value, String> {
        let fast = self.bcx.create_block();
        let slow = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);

        let low = self.bcx.ins().band_imm_s(a, 1);
        let is_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
        let (fast_ok, is_int_for_result) = match symbol {
            RuntimeSymbol::Neg => {
                // `-JIT_INT_MIN` 超出 63 位内联范围，必须走 helper/回退。
                let min_tag = encode_int(JIT_INT_MIN).expect("JIT_INT_MIN fits");
                let not_min = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, a, min_tag as i64);
                (self.bcx.ins().band(is_int, not_min), is_int)
            }
            RuntimeSymbol::Invert => (is_int, is_int),
            RuntimeSymbol::Not => {
                // `!` 是严格布尔取反：非布尔值交给 helper 后回退解释器报错。
                let is_false = self.bcx.ins().icmp_imm_s(IntCC::Equal, a, JIT_FALSE as i64);
                let is_true = self.bcx.ins().icmp_imm_s(IntCC::Equal, a, JIT_TRUE as i64);
                (self.bcx.ins().bor(is_false, is_true), is_int)
            }
            RuntimeSymbol::TruthyNot => {
                // 合法内联值：任意奇数（整数）、none(0)、false(2)、true(4)。
                let is_even = self.bcx.ins().icmp_imm_s(IntCC::Equal, low, 0);
                let in_bool_none =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, a, JIT_TRUE as i64);
                let even_ok = self.bcx.ins().band(is_even, in_bool_none);
                (self.bcx.ins().bor(is_int, even_ok), is_int)
            }
            _ => return Err(format!("not an inline unary symbol: {symbol:?}")),
        };
        let slow_for_entry = slow;
        self.bcx.ins().brif(fast_ok, fast, &[], slow_for_entry, &[]);

        self.bcx.switch_to_block(fast);
        let result = match symbol {
            RuntimeSymbol::Neg => {
                // tagged(-x) = 2 - tagged(x)
                let two = self.iconst(2);
                self.bcx.ins().isub(two, a)
            }
            RuntimeSymbol::Invert => self.bcx.ins().ineg(a),
            RuntimeSymbol::Not => {
                let flip = self.iconst(JIT_FALSE ^ JIT_TRUE);
                self.bcx.ins().bxor(a, flip)
            }
            RuntimeSymbol::TruthyNot => {
                let int_truthy = self.bcx.ins().icmp_imm_s(
                    IntCC::NotEqual,
                    a,
                    encode_int(0).expect("zero encodes") as i64,
                );
                let bool_truthy = self.bcx.ins().icmp_imm_s(IntCC::Equal, a, JIT_TRUE as i64);
                let truthy = self
                    .bcx
                    .ins()
                    .select(is_int_for_result, int_truthy, bool_truthy);
                let t = self.iconst(JIT_TRUE);
                let f = self.iconst(JIT_FALSE);
                self.bcx.ins().select(truthy, f, t)
            }
            _ => unreachable!("checked above"),
        };
        self.bcx.ins().jump(join, &[BlockArg::Value(result)]);

        self.bcx.switch_to_block(slow);
        let ctx = self.ctx_ptr;
        let sym = self.iconst(symbol as u64);
        let call = self.bcx.ins().call(self.rt_unary, &[ctx, sym, a]);
        let result = self.bcx.inst_results(call)[0];
        let is_bail = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
        let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, is_bail, 0);
        self.guard(ok, on_fail, None)?;
        self.bcx.ins().jump(join, &[BlockArg::Value(result)]);

        self.bcx.switch_to_block(join);
        Ok(self.bcx.block_params(join)[0])
    }

    /// 位运算/移位内联快路径：两侧均为内联整数时直接运算；移位量越界、
    /// 左移结果超出内联范围或存在非整数表示时回落 helper 保持精确语义。
    fn lower_inline_int_bitwise(
        &mut self,
        symbol: RuntimeSymbol,
        a: Value,
        b: Value,
        on_fail: BailoutId,
    ) -> Result<Value, String> {
        let fast = self.bcx.create_block();
        let slow = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);

        // 两操作数都是内联整数 <=> `(a & b & 1) != 0`。
        let low = self.bcx.ins().band(a, b);
        let low = self.bcx.ins().band_imm_s(low, 1);
        let both_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
        let is_shift = matches!(symbol, RuntimeSymbol::LShift | RuntimeSymbol::RShift);
        let fast_ok = if is_shift {
            let y = self.bcx.ins().sshr_imm_s(b, 1);
            let y_nonneg = self
                .bcx
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, y, 0);
            let y_small = self.bcx.ins().icmp_imm_s(IntCC::SignedLessThan, y, 64);
            let range = self.bcx.ins().band(y_nonneg, y_small);
            self.bcx.ins().band(both_int, range)
        } else {
            both_int
        };
        self.bcx.ins().brif(fast_ok, fast, &[], slow, &[]);

        self.bcx.switch_to_block(fast);
        let x = self.bcx.ins().sshr_imm_s(a, 1);
        let y = self.bcx.ins().sshr_imm_s(b, 1);
        match symbol {
            RuntimeSymbol::BitAnd | RuntimeSymbol::BitOr | RuntimeSymbol::BitXor => {
                let r = match symbol {
                    RuntimeSymbol::BitAnd => self.bcx.ins().band(x, y),
                    RuntimeSymbol::BitOr => self.bcx.ins().bor(x, y),
                    RuntimeSymbol::BitXor => self.bcx.ins().bxor(x, y),
                    _ => unreachable!("checked above"),
                };
                let shifted = self.bcx.ins().ishl_imm_s(r, 1);
                let tagged = self.bcx.ins().bor_imm_s(shifted, 1);
                self.bcx.ins().jump(join, &[BlockArg::Value(tagged)]);
            }
            RuntimeSymbol::LShift => {
                let r = self.bcx.ins().ishl(x, y);
                let back = self.bcx.ins().sshr(r, y);
                let roundtrip = self.bcx.ins().icmp(IntCC::Equal, back, x);
                let ge_min =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, r, JIT_INT_MIN);
                let le_max =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::SignedLessThanOrEqual, r, JIT_INT_MAX);
                let in_range = self.bcx.ins().band(ge_min, le_max);
                let in_range = self.bcx.ins().band(roundtrip, in_range);
                let shifted = self.bcx.ins().ishl_imm_s(r, 1);
                let tagged = self.bcx.ins().bor_imm_s(shifted, 1);
                self.bcx
                    .ins()
                    .brif(in_range, join, &[BlockArg::Value(tagged)], slow, &[]);
            }
            RuntimeSymbol::RShift => {
                let r = self.bcx.ins().sshr(x, y);
                let shifted = self.bcx.ins().ishl_imm_s(r, 1);
                let tagged = self.bcx.ins().bor_imm_s(shifted, 1);
                self.bcx.ins().jump(join, &[BlockArg::Value(tagged)]);
            }
            _ => unreachable!("only bitwise symbols call this"),
        }

        self.bcx.switch_to_block(slow);
        let ctx = self.ctx_ptr;
        let sym = self.iconst(symbol as u64);
        let call = self.bcx.ins().call(self.rt_binary, &[ctx, sym, a, b]);
        let result = self.bcx.inst_results(call)[0];
        let is_bail = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
        let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, is_bail, 0);
        self.guard(ok, on_fail, None)?;
        self.bcx.ins().jump(join, &[BlockArg::Value(result)]);

        self.bcx.switch_to_block(join);
        Ok(self.bcx.block_params(join)[0])
    }

    fn store_slot(&mut self, slot: u32, value: Value) {
        if let Some(&var) = self.vars.get(slot as usize) {
            self.bcx.def_var(var, value);
        }
    }

    /// 计算本帧影子槽 / 回退操作数栈基址。仅在回退等冷路径或含循环函数的
    /// 序言调用，无循环函数的热序言不触碰影子内存。
    fn compute_frame_bases(&mut self) -> (Value, Value) {
        let frames = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, frames) as i32,
        );
        let frame_stride = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, frame_stride) as i32,
        );
        let frame_off = self.bcx.ins().imul(self.my_idx, frame_stride);
        let frame_off = self.bcx.ins().ishl_imm_s(frame_off, 3);
        let slots_base = self.bcx.ins().iadd(frames, frame_off);
        let stacks = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, stacks) as i32,
        );
        let stack_stride = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, stack_stride) as i32,
        );
        let stack_off = self.bcx.ins().imul(self.my_idx, stack_stride);
        let stack_off = self.bcx.ins().ishl_imm_s(stack_off, 3);
        let stacks_base = self.bcx.ins().iadd(stacks, stack_off);
        (slots_base, stacks_base)
    }

    /// 把全部局部槽从 SSA 变量同步回影子内存，供宿主回退物化解释器帧。
    fn sync_locals_to_memory(&mut self, slots_base: Value) {
        for slot in 0..self.ir.frame_slots {
            let Some(&var) = self.vars.get(slot as usize) else {
                continue;
            };
            let value = self.bcx.use_var(var);
            let addr = self.bcx.ins().iadd_imm_s(slots_base, i64::from(slot) * 8);
            self.bcx
                .ins()
                .store(MemFlagsData::trusted(), value, addr, 0);
        }
    }

    /// 写入回退记录：局部槽、操作数栈快照、PC、调用实参数与帧元数据，
    /// 并直接返回 [`JIT_BAIL`]。
    fn emit_bail_body(&mut self, on_fail: BailoutId, argc: Option<u64>) -> Result<(), String> {
        let deopt = self
            .ir
            .deopt(on_fail)
            .ok_or_else(|| format!("unknown {on_fail}"))?
            .clone();
        let (slots_base, stacks_base) = if self.eager_bases {
            (self.slots_base, self.stacks_base)
        } else {
            self.compute_frame_bases()
        };
        // 回退物化读取的是影子帧内存，先把寄存器中的局部变量落回内存。
        self.sync_locals_to_memory(slots_base);
        for (i, reg) in deopt.stack.iter().enumerate() {
            let val = self.vreg(*reg)?;
            let addr = self.bcx.ins().iadd_imm_s(stacks_base, (i as i64) * 8);
            self.bcx.ins().store(MemFlagsData::trusted(), val, addr, 0);
        }
        let idx_bytes = self.bcx.ins().ishl_imm_s(self.my_idx, 3);
        let lens = load_field(&mut self.bcx, self.ctx_ptr, offset_of!(JitCtx, lens) as i32);
        let lens_addr = self.bcx.ins().iadd(lens, idx_bytes);
        let len = self.bcx.ins().iconst(types::I64, deopt.stack.len() as i64);
        self.bcx
            .ins()
            .store(MemFlagsData::trusted(), len, lens_addr, 0);
        let pcs = load_field(&mut self.bcx, self.ctx_ptr, offset_of!(JitCtx, pcs) as i32);
        let pcs_addr = self.bcx.ins().iadd(pcs, idx_bytes);
        let pc = self.bcx.ins().iconst(types::I64, deopt.pc as i64);
        self.bcx
            .ins()
            .store(MemFlagsData::trusted(), pc, pcs_addr, 0);
        let argcs = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, argcs) as i32,
        );
        let argcs_addr = self.bcx.ins().iadd(argcs, idx_bytes);
        let argc_val = self.bcx.ins().iconst(types::I64, argc.unwrap_or(0) as i64);
        self.bcx
            .ins()
            .store(MemFlagsData::trusted(), argc_val, argcs_addr, 0);
        // 帧所属编译函数 ID 与入口类型：`(func_id << 3) | kind`。
        let funcs = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, funcs) as i32,
        );
        let func_slot = self.bcx.ins().iadd(funcs, idx_bytes);
        let fid = self.bcx.ins().iconst(types::I64, self.func_id as i64);
        let fid_shifted = self.bcx.ins().ishl_imm_s(fid, 3);
        let packed = self.bcx.ins().bor(fid_shifted, self.entry_kind);
        self.bcx
            .ins()
            .store(MemFlagsData::trusted(), packed, func_slot, 0);
        // 只有最内层回退帧设置 `depth = my_idx + 1`；父帧继续向上传播时不覆盖。
        let depth = load_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, depth) as i32,
        );
        let mine = self.bcx.ins().iadd_imm_s(self.my_idx, 1);
        let unset = self.bcx.ins().icmp_imm_s(IntCC::Equal, depth, 0);
        let new_depth = self.bcx.ins().select(unset, mine, depth);
        store_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, depth) as i32,
            new_depth,
        );
        let status = self.iconst(JIT_BAIL);
        self.bcx.ins().return_(&[status]);
        Ok(())
    }

    /// 守卫：`ok`（i8 布尔）为假时在 `on_fail` 回退；成功后继续在新块中发射。
    fn guard(&mut self, ok: Value, on_fail: BailoutId, argc: Option<u64>) -> Result<(), String> {
        let cont = self.bcx.create_block();
        let fail = self.bcx.create_block();
        self.bcx.ins().brif(ok, cont, &[], fail, &[]);
        self.bcx.switch_to_block(fail);
        self.emit_bail_body(on_fail, argc)?;
        self.bcx.switch_to_block(cont);
        Ok(())
    }

    /// 标记本次回退源于帧深度上限，宿主据此扩大 scratch 容量。
    fn mark_depth_overflow(&mut self) {
        let one = self.iconst(1);
        store_field(
            &mut self.bcx,
            self.ctx_ptr,
            offset_of!(JitCtx, depth_overflow) as i32,
            one,
        );
    }

    fn lower_inst(&mut self, inst: &IrInst) -> Result<(), String> {
        match inst {
            IrInst::ConstInt { dst, value } => {
                let tagged = encode_int(*value).ok_or_else(|| {
                    format!("const int {value} out of inline range (lowering should reject)")
                })?;
                let v = self.iconst(tagged);
                self.vregs.insert(*dst, v);
            }
            IrInst::ConstBool { dst, value } => {
                let v = self.iconst(encode_bool(*value));
                self.vregs.insert(*dst, v);
            }
            IrInst::ConstNone { dst } => {
                let v = self.iconst(JIT_NONE);
                self.vregs.insert(*dst, v);
            }
            IrInst::LoadSlot { dst, slot } => {
                let v = self.load_slot(*slot);
                self.vregs.insert(*dst, v);
            }
            IrInst::StoreSlot { slot, src } => {
                let v = self.vreg(*src)?;
                self.store_slot(*slot, v);
            }
            IrInst::Drop { .. } => {}
            IrInst::UnboxInt { dst, src, on_fail } => {
                let s = self.vreg(*src)?;
                let low = self.bcx.ins().band_imm_s(s, 1);
                let ok = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
                self.guard(ok, *on_fail, None)?;
                self.vregs.insert(*dst, s);
            }
            IrInst::CheckedIntOp {
                dst,
                op,
                lhs,
                rhs,
                on_fail,
            } => {
                let a = self.vreg(*lhs)?;
                let b = self.vreg(*rhs)?;
                let (result, ok) = match op {
                    IntOp::Add => {
                        // (2x+1) + (2y+1) - 1 = 2(x+y)+1
                        let b1 = self.bcx.ins().iadd_imm_s(b, -1);
                        let (res, ov) = self.bcx.ins().sadd_overflow(a, b1);
                        let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, ov, 0);
                        (res, ok)
                    }
                    IntOp::Sub => {
                        // (2x+1) - (2y+1) + 1 = 2(x-y)+1
                        let b1 = self.bcx.ins().iadd_imm_s(b, -1);
                        let (res, ov) = self.bcx.ins().ssub_overflow(a, b1);
                        let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, ov, 0);
                        (res, ok)
                    }
                    IntOp::Mul => {
                        let x = self.bcx.ins().sshr_imm_s(a, 1);
                        let y = self.bcx.ins().sshr_imm_s(b, 1);
                        let (r, ov) = self.bcx.ins().smul_overflow(x, y);
                        let no_ov = self.bcx.ins().icmp_imm_s(IntCC::Equal, ov, 0);
                        let shifted = self.bcx.ins().ishl_imm_s(r, 1);
                        let back = self.bcx.ins().sshr_imm_s(shifted, 1);
                        let in_range = self.bcx.ins().icmp(IntCC::Equal, back, r);
                        let ok = self.bcx.ins().band(no_ov, in_range);
                        let res = self.bcx.ins().bor_imm_s(shifted, 1);
                        (res, ok)
                    }
                };
                self.guard(ok, *on_fail, None)?;
                self.vregs.insert(*dst, result);
            }
            IrInst::IntCompare { dst, op, lhs, rhs } => {
                let a = self.vreg(*lhs)?;
                let b = self.vreg(*rhs)?;
                let cc = match op {
                    CmpOp::Eq => IntCC::Equal,
                    CmpOp::Ne => IntCC::NotEqual,
                    CmpOp::Lt => IntCC::SignedLessThan,
                    CmpOp::Le => IntCC::SignedLessThanOrEqual,
                    CmpOp::Gt => IntCC::SignedGreaterThan,
                    CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
                };
                let bit = self.bcx.ins().icmp(cc, a, b);
                let ext = self.bcx.ins().uextend(types::I64, bit);
                // 0 -> FALSE(2), 1 -> TRUE(4)
                let shifted = self.bcx.ins().ishl_imm_s(ext, 1);
                let tagged = self.bcx.ins().iadd_imm_s(shifted, 2);
                self.vregs.insert(*dst, tagged);
            }
            IrInst::ToBool { dst, src, on_fail } => {
                let s = self.vreg(*src)?;
                let low = self.bcx.ins().band_imm_s(s, 1);
                let is_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
                let int_truthy = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, s, 1);
                let is_true = self.bcx.ins().icmp_imm_s(IntCC::Equal, s, JIT_TRUE as i64);
                let truthy = self.bcx.ins().select(is_int, int_truthy, is_true);
                // 偶数编码只允许 none(0) / false(2) / true(4)。
                let is_even = self.bcx.ins().icmp_imm_s(IntCC::Equal, low, 0);
                let in_range =
                    self.bcx
                        .ins()
                        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, s, JIT_TRUE as i64);
                let even_ok = self.bcx.ins().band(is_even, in_range);
                let valid = self.bcx.ins().bor(is_int, even_ok);
                self.guard(valid, *on_fail, None)?;
                let t = self.iconst(JIT_TRUE);
                let f = self.iconst(JIT_FALSE);
                let out = self.bcx.ins().select(truthy, t, f);
                self.vregs.insert(*dst, out);
            }
            IrInst::CallRuntime {
                dst,
                symbol,
                args,
                on_fail,
                ..
            } => {
                let mut vals = Vec::with_capacity(args.len());
                for arg in args {
                    vals.push(self.vreg(*arg)?);
                }
                if args.len() == 2 && matches!(symbol, RuntimeSymbol::Mod | RuntimeSymbol::Div) {
                    // 内联整数快路径：`%` / `/` 的纯 Int 常见情形不再跨 helper
                    // 装箱；分母为零、非 Int、非整除或结果超出内联范围时回落到
                    // 原 helper，保持与解释器完全一致的语义与错误。
                    let result =
                        self.lower_inline_int_runtime(*symbol, vals[0], vals[1], *on_fail)?;
                    if let Some(dst) = dst {
                        self.vregs.insert(*dst, result);
                    }
                } else if args.len() == 2
                    && matches!(
                        *symbol,
                        RuntimeSymbol::Eq
                            | RuntimeSymbol::Ne
                            | RuntimeSymbol::Lt
                            | RuntimeSymbol::Le
                            | RuntimeSymbol::Gt
                            | RuntimeSymbol::Ge
                    )
                {
                    let result =
                        self.lower_inline_int_compare(*symbol, vals[0], vals[1], *on_fail)?;
                    if let Some(dst) = dst {
                        self.vregs.insert(*dst, result);
                    }
                } else if args.len() == 2
                    && matches!(
                        *symbol,
                        RuntimeSymbol::BitAnd
                            | RuntimeSymbol::BitOr
                            | RuntimeSymbol::BitXor
                            | RuntimeSymbol::LShift
                            | RuntimeSymbol::RShift
                    )
                {
                    let result =
                        self.lower_inline_int_bitwise(*symbol, vals[0], vals[1], *on_fail)?;
                    if let Some(dst) = dst {
                        self.vregs.insert(*dst, result);
                    }
                } else if args.len() == 1
                    && matches!(
                        *symbol,
                        RuntimeSymbol::Neg
                            | RuntimeSymbol::Not
                            | RuntimeSymbol::Invert
                            | RuntimeSymbol::TruthyNot
                    )
                {
                    let result = self.lower_inline_int_unary(*symbol, vals[0], *on_fail)?;
                    if let Some(dst) = dst {
                        self.vregs.insert(*dst, result);
                    }
                } else {
                    let ctx = self.ctx_ptr;
                    let result = if symbol.is_unary() {
                        let sym = self.iconst(*symbol as u64);
                        let call = self.bcx.ins().call(self.rt_unary, &[ctx, sym, vals[0]]);
                        self.bcx.inst_results(call)[0]
                    } else {
                        let sym = self.iconst(*symbol as u64);
                        let call = self
                            .bcx
                            .ins()
                            .call(self.rt_binary, &[ctx, sym, vals[0], vals[1]]);
                        self.bcx.inst_results(call)[0]
                    };
                    let is_bail = self
                        .bcx
                        .ins()
                        .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
                    let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, is_bail, 0);
                    self.guard(ok, *on_fail, None)?;
                    if let Some(dst) = dst {
                        self.vregs.insert(*dst, result);
                    }
                }
            }
            IrInst::CallSelf { dst, args, on_fail } => {
                let argc = args.len() as u64;
                let mut vals = Vec::with_capacity(args.len());
                for arg in args {
                    vals.push(self.vreg(*arg)?);
                }
                // 深度检查：my_idx + 1 >= max_frames 时在调用点回退。
                let max_frames = load_field(
                    &mut self.bcx,
                    self.ctx_ptr,
                    offset_of!(JitCtx, max_frames) as i32,
                );
                let child_idx = self.bcx.ins().iadd_imm_s(self.my_idx, 1);
                let depth_ok = self
                    .bcx
                    .ins()
                    .icmp(IntCC::SignedLessThan, child_idx, max_frames);
                let depth_fail = self.bcx.create_block();
                let depth_ok_block = self.bcx.create_block();
                self.bcx
                    .ins()
                    .brif(depth_ok, depth_ok_block, &[], depth_fail, &[]);
                self.bcx.switch_to_block(depth_fail);
                self.mark_depth_overflow();
                self.emit_bail_body(*on_fail, None)?;
                self.bcx.switch_to_block(depth_ok_block);
                // 子帧实参经寄存器传入，返回值直接是结果或 `JIT_BAIL`。
                let ctx = self.ctx_ptr;
                let child_idx_shifted = self.bcx.ins().ishl_imm_s(child_idx, 3);
                let kind = self.iconst(JIT_FRAME_SELF);
                let child_dk = self.bcx.ins().bor(child_idx_shifted, kind);
                let mut call_args = Vec::with_capacity(vals.len() + 2);
                call_args.push(ctx);
                call_args.push(child_dk);
                call_args.extend_from_slice(&vals);
                let call = self.bcx.ins().call(self.self_ref, &call_args);
                let result = self.bcx.inst_results(call)[0];
                let bailed = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
                let ok_block = self.bcx.create_block();
                let fail_block = self.bcx.create_block();
                self.bcx.ins().brif(bailed, fail_block, &[], ok_block, &[]);
                // 子帧回退：写当前帧自己的回退记录（不覆盖 depth），继续向上返回。
                self.bcx.switch_to_block(fail_block);
                self.emit_bail_body(*on_fail, Some(argc))?;
                self.bcx.switch_to_block(ok_block);
                self.vregs.insert(*dst, result);
            }
            IrInst::LoadGlobal {
                dst,
                idx,
                site,
                pc: _,
                on_fail,
            } => {
                // 内联全局访问 IC：epoch 相等时直接读 `global_ic[site]` 的缓存值，
                // 未命中才调用 helper（helper 负责解析并回写缓存槽）。
                let ctx = self.ctx_ptr;
                let epoch_ptr = load_field(
                    &mut self.bcx,
                    ctx,
                    offset_of!(JitCtx, global_epoch_ptr) as i32,
                );
                let epoch =
                    self.bcx
                        .ins()
                        .atomic_load(types::I64, MemFlagsData::trusted(), epoch_ptr);
                let ic_base = load_field(&mut self.bcx, ctx, offset_of!(JitCtx, global_ic) as i32);
                let ic_addr = self
                    .bcx
                    .ins()
                    .iadd_imm_s(ic_base, i64::from(*site) * JIT_CALL_IC_SIZE as i64);
                let cached_epoch =
                    self.bcx
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ic_addr, 0);
                let hit = self.bcx.ins().icmp(IntCC::Equal, cached_epoch, epoch);
                let fast = self.bcx.create_block();
                let slow = self.bcx.create_block();
                let join = self.bcx.create_block();
                self.bcx.append_block_param(join, types::I64);
                self.bcx.ins().brif(hit, fast, &[], slow, &[]);

                self.bcx.switch_to_block(fast);
                let cached = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), ic_addr, 8);
                self.bcx.ins().jump(join, &[BlockArg::Value(cached)]);

                self.bcx.switch_to_block(slow);
                let idx_val = self.iconst(u64::from(*idx));
                let site_val = self.iconst(u64::from(*site));
                let frame_val = self.my_idx;
                let call = self
                    .bcx
                    .ins()
                    .call(self.load_global, &[ctx, frame_val, site_val, idx_val]);
                let loaded = self.bcx.inst_results(call)[0];
                self.bcx.ins().jump(join, &[BlockArg::Value(loaded)]);

                self.bcx.switch_to_block(join);
                let result = self.bcx.block_params(join)[0];
                let is_bail = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
                let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, is_bail, 0);
                self.guard(ok, *on_fail, None)?;
                self.vregs.insert(*dst, result);
            }
            IrInst::StoreGlobal {
                idx,
                site: _,
                src,
                pc: _,
                on_fail,
            } => {
                let val = self.vreg(*src)?;
                let idx_val = self.iconst(u64::from(*idx));
                let ctx = self.ctx_ptr;
                let frame_val = self.my_idx;
                let call = self
                    .bcx
                    .ins()
                    .call(self.store_global, &[ctx, frame_val, idx_val, val]);
                let status = self.bcx.inst_results(call)[0];
                let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, 0);
                self.guard(ok, *on_fail, None)?;
            }
            IrInst::CallGlobal {
                dst,
                args,
                global_idx,
                site,
                pc: _,
                on_fail,
            } => {
                let argc = args.len() as u64;
                let call_sig = self
                    .call_sigs
                    .get(args.len())
                    .copied()
                    .ok_or_else(|| format!("call argc {argc} exceeds MAX_JIT_PARAMS"))?;
                let mut vals = Vec::with_capacity(args.len());
                for arg in args {
                    vals.push(self.vreg(*arg)?);
                }
                // 调用点 IC：共享纪元相等时直接取缓存目标，否则经 helper 解析。
                let ctx = self.ctx_ptr;
                let epoch_ptr =
                    load_field(&mut self.bcx, ctx, offset_of!(JitCtx, epoch_ptr) as i32);
                let epoch =
                    self.bcx
                        .ins()
                        .atomic_load(types::I64, MemFlagsData::trusted(), epoch_ptr);
                let ic_base = load_field(&mut self.bcx, ctx, offset_of!(JitCtx, call_ic) as i32);
                let ic_addr = self
                    .bcx
                    .ins()
                    .iadd_imm_s(ic_base, i64::from(*site) * JIT_CALL_IC_SIZE as i64);
                let cached_epoch =
                    self.bcx
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ic_addr, 0);
                let hit = self.bcx.ins().icmp(IntCC::Equal, cached_epoch, epoch);
                let fast = self.bcx.create_block();
                let slow = self.bcx.create_block();
                let have = self.bcx.create_block();
                self.bcx.append_block_param(have, types::I64);
                self.bcx.ins().brif(hit, fast, &[], slow, &[]);

                self.bcx.switch_to_block(fast);
                let cached_target =
                    self.bcx
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ic_addr, 8);
                self.bcx.ins().jump(have, &[BlockArg::Value(cached_target)]);

                self.bcx.switch_to_block(slow);
                let frame_val = self.my_idx;
                let site_val = self.iconst(u64::from(*site));
                let gidx_val = self.iconst(u64::from(*global_idx));
                let argc_val = self.iconst(argc);
                let call = self.bcx.ins().call(
                    self.resolve_call,
                    &[ctx, frame_val, site_val, gidx_val, argc_val],
                );
                let resolved = self.bcx.inst_results(call)[0];
                self.bcx.ins().jump(have, &[BlockArg::Value(resolved)]);

                self.bcx.switch_to_block(have);
                let target = self.bcx.block_params(have)[0];
                let has_target = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, target, 0);
                let dispatch = self.bcx.create_block();
                let missing = self.bcx.create_block();
                self.bcx.ins().brif(has_target, dispatch, &[], missing, &[]);
                self.bcx.switch_to_block(missing);
                self.emit_bail_body(*on_fail, None)?;
                self.bcx.switch_to_block(dispatch);

                // 深度守卫：my_idx + 1 >= max_frames 时在调用点回退。
                let max_frames =
                    load_field(&mut self.bcx, ctx, offset_of!(JitCtx, max_frames) as i32);
                let child_idx = self.bcx.ins().iadd_imm_s(self.my_idx, 1);
                let depth_ok = self
                    .bcx
                    .ins()
                    .icmp(IntCC::SignedLessThan, child_idx, max_frames);
                let depth_fail = self.bcx.create_block();
                let depth_ok_block = self.bcx.create_block();
                self.bcx
                    .ins()
                    .brif(depth_ok, depth_ok_block, &[], depth_fail, &[]);
                self.bcx.switch_to_block(depth_fail);
                self.mark_depth_overflow();
                self.emit_bail_body(*on_fail, None)?;
                self.bcx.switch_to_block(depth_ok_block);
                // 目标帧入口类型（轻量 / 重函数）与 `depth << 3` 合成 `depth_kind`。
                let kind = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), target, 16);
                let child_shifted = self.bcx.ins().ishl_imm_s(child_idx, 3);
                let child_dk = self.bcx.ins().bor(child_shifted, kind);
                let entry = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), target, 0);
                let mut call_args = Vec::with_capacity(vals.len() + 2);
                call_args.push(ctx);
                call_args.push(child_dk);
                call_args.extend_from_slice(&vals);
                let call = self.bcx.ins().call_indirect(call_sig, entry, &call_args);
                let result = self.bcx.inst_results(call)[0];
                let bailed = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
                let ok_block = self.bcx.create_block();
                let fail_block = self.bcx.create_block();
                self.bcx.ins().brif(bailed, fail_block, &[], ok_block, &[]);
                self.bcx.switch_to_block(fail_block);
                // 子帧回退：写当前帧记录（argc 快照）并保留已激活的子帧记录。
                self.emit_bail_body(*on_fail, Some(argc))?;
                self.bcx.switch_to_block(ok_block);
                self.vregs.insert(*dst, result);
            }
            IrInst::Safepoint { work, on_fail } => {
                // 倒计时保存在本帧变量里，由 Cranelift 分配到寄存器/栈槽。
                let tick = self.bcx.use_var(self.tick_var);
                let is_zero = self.bcx.ins().icmp_imm_s(IntCC::Equal, tick, 0);
                let slow = self.bcx.create_block();
                let fast = self.bcx.create_block();
                let join = self.bcx.create_block();
                self.bcx.ins().brif(is_zero, slow, &[], fast, &[]);
                self.bcx.switch_to_block(fast);
                let dec = self.bcx.ins().iadd_imm_s(tick, -1);
                self.bcx.def_var(self.tick_var, dec);
                self.bcx.ins().jump(join, &[]);
                self.bcx.switch_to_block(slow);
                let work_val = self.iconst(*work);
                self.bcx.def_var(self.tick_var, work_val);
                let ctx = self.ctx_ptr;
                let call = self.bcx.ins().call(self.safepoint, &[ctx, work_val]);
                let status = self.bcx.inst_results(call)[0];
                let bad = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, status, 0);
                let after = self.bcx.create_block();
                let fail = self.bcx.create_block();
                self.bcx.ins().brif(bad, fail, &[], after, &[]);
                self.bcx.switch_to_block(after);
                self.bcx.ins().jump(join, &[]);
                self.bcx.switch_to_block(fail);
                self.emit_bail_body(*on_fail, None)?;
                self.bcx.switch_to_block(join);
            }
        }
        Ok(())
    }

    fn lower_terminator(
        &mut self,
        term: &super::ir::Terminator,
        cl_blocks: &[ClBlock],
    ) -> Result<(), String> {
        match term {
            super::ir::Terminator::Jump(target) => {
                let block = cl_blocks
                    .get(target.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("jump to unknown {target}"))?;
                self.bcx.ins().jump(block, &[]);
            }
            super::ir::Terminator::Branch {
                cond,
                then_block,
                else_block,
            } => {
                let c = self.vreg(*cond)?;
                let then_blk = cl_blocks
                    .get(then_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("branch to unknown {then_block}"))?;
                let else_blk = cl_blocks
                    .get(else_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("branch to unknown {else_block}"))?;
                let is_true = self.bcx.ins().icmp_imm_s(IntCC::Equal, c, JIT_TRUE as i64);
                self.bcx.ins().brif(is_true, then_blk, &[], else_blk, &[]);
            }
            super::ir::Terminator::BranchInt {
                op,
                lhs,
                rhs,
                negate,
                then_block,
                else_block,
            } => {
                let a = self.vreg(*lhs)?;
                let b = self.vreg(*rhs)?;
                let cc = match (op, *negate) {
                    (CmpOp::Eq, false) | (CmpOp::Ne, true) => IntCC::Equal,
                    (CmpOp::Ne, false) | (CmpOp::Eq, true) => IntCC::NotEqual,
                    (CmpOp::Lt, false) | (CmpOp::Ge, true) => IntCC::SignedLessThan,
                    (CmpOp::Le, false) | (CmpOp::Gt, true) => IntCC::SignedLessThanOrEqual,
                    (CmpOp::Gt, false) | (CmpOp::Le, true) => IntCC::SignedGreaterThan,
                    (CmpOp::Ge, false) | (CmpOp::Lt, true) => IntCC::SignedGreaterThanOrEqual,
                };
                let bit = self.bcx.ins().icmp(cc, a, b);
                let then_blk = cl_blocks
                    .get(then_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("jump to unknown {then_block}"))?;
                let else_blk = cl_blocks
                    .get(else_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("jump to unknown {else_block}"))?;
                self.bcx.ins().brif(bit, then_blk, &[], else_blk, &[]);
            }
            super::ir::Terminator::CmpBranch {
                symbol,
                lhs,
                rhs,
                negate,
                on_fail,
                then_block,
                else_block,
            } => {
                let a = self.vreg(*lhs)?;
                let b = self.vreg(*rhs)?;
                let cc = match symbol {
                    RuntimeSymbol::Eq => IntCC::Equal,
                    RuntimeSymbol::Ne => IntCC::NotEqual,
                    RuntimeSymbol::Lt => IntCC::SignedLessThan,
                    RuntimeSymbol::Le => IntCC::SignedLessThanOrEqual,
                    RuntimeSymbol::Gt => IntCC::SignedGreaterThan,
                    RuntimeSymbol::Ge => IntCC::SignedGreaterThanOrEqual,
                    other => return Err(format!("CmpBranch symbol is not a compare: {other:?}")),
                };
                let cc = if *negate {
                    match cc {
                        IntCC::Equal => IntCC::NotEqual,
                        IntCC::NotEqual => IntCC::Equal,
                        IntCC::SignedLessThan => IntCC::SignedGreaterThanOrEqual,
                        IntCC::SignedLessThanOrEqual => IntCC::SignedGreaterThan,
                        IntCC::SignedGreaterThan => IntCC::SignedLessThanOrEqual,
                        IntCC::SignedGreaterThanOrEqual => IntCC::SignedLessThan,
                        other => other,
                    }
                } else {
                    cc
                };
                let then_blk = cl_blocks
                    .get(then_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("branch to unknown {then_block}"))?;
                let else_blk = cl_blocks
                    .get(else_block.0 as usize)
                    .copied()
                    .ok_or_else(|| format!("branch to unknown {else_block}"))?;
                let fast = self.bcx.create_block();
                let slow = self.bcx.create_block();
                let low = self.bcx.ins().band(a, b);
                let low = self.bcx.ins().band_imm_s(low, 1);
                let both_int = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, 0);
                self.bcx.ins().brif(both_int, fast, &[], slow, &[]);

                self.bcx.switch_to_block(fast);
                let x = self.bcx.ins().sshr_imm_s(a, 1);
                let y = self.bcx.ins().sshr_imm_s(b, 1);
                let bit = self.bcx.ins().icmp(cc, x, y);
                self.bcx.ins().brif(bit, then_blk, &[], else_blk, &[]);

                // 非内联整数：走运行时 helper 比较，回退则按比较前 PC 物化。
                self.bcx.switch_to_block(slow);
                let ctx = self.ctx_ptr;
                let sym = self.iconst(*symbol as u64);
                let call = self.bcx.ins().call(self.rt_binary, &[ctx, sym, a, b]);
                let result = self.bcx.inst_results(call)[0];
                let is_bail = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, result, JIT_BAIL as i64);
                let bail_blk = self.bcx.create_block();
                let cmp_blk = self.bcx.create_block();
                self.bcx.ins().brif(is_bail, bail_blk, &[], cmp_blk, &[]);
                self.bcx.switch_to_block(bail_blk);
                self.emit_bail_body(*on_fail, None)?;
                self.bcx.switch_to_block(cmp_blk);
                // helper 成功时返回 tagged bool：跳转条件为「比较结果为真」
                // 或「比较结果为假」（`negate`）。
                let want = if *negate { JIT_FALSE } else { JIT_TRUE };
                let bit = self.bcx.ins().icmp_imm_s(IntCC::Equal, result, want as i64);
                self.bcx.ins().brif(bit, then_blk, &[], else_blk, &[]);
            }
            super::ir::Terminator::Return { value } => {
                let v = match value {
                    Some(reg) => self.vreg(*reg)?,
                    None => self.iconst(JIT_NONE),
                };
                if self.ir.sync_return_slots {
                    let slots_base = if self.eager_bases {
                        self.slots_base
                    } else {
                        self.compute_frame_bases().0
                    };
                    self.sync_locals_to_memory(slots_base);
                }
                self.bcx.ins().return_(&[v]);
            }
            super::ir::Terminator::Bailout(id) => {
                self.emit_bail_body(*id, None)?;
            }
        }
        Ok(())
    }
}

/// 供测试 / 诊断使用：给定 IR 编译并返回入口。
#[cfg(test)]
pub fn compile_for_test(ir: Arc<JitIr>) -> Result<CompiledFunction, String> {
    compile_ir(ir)
}
