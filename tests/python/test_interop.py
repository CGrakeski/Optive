"""Run after cargo build -p optive-python: PYTHONPATH=python python -m unittest discover -s tests/python."""
import gc
import os
from pathlib import Path
import subprocess
import sys
import unittest
import weakref
from concurrent.futures import ThreadPoolExecutor

import optive

ROOT = Path(__file__).resolve().parents[2]
OPS = str(ROOT / "tests/python/ops.tive")
sys.path.insert(0, str(ROOT / "tests/python"))
import hooks

class InteropTests(unittest.TestCase):
    def setUp(self):
        self.engine = optive.Engine()
    def tearDown(self):
        hooks.saved = None
        self.engine.close()
        gc.collect()

    def test_module_and_callbacks_both_directions(self):
        mod = self.engine.load(OPS)
        self.assertEqual(list(mod.transform([1, 2, 3], lambda x: x * 2)), [2, 4, 6])
        self.assertEqual(mod.add(a=20, b=22), 42)
        self.assertIs(self.engine.load(OPS), mod)

    def test_standard_library_optive_hosted(self):
        self.assertEqual(self.engine.eval('var f = std.language.Python.from("functools")\nfunc add(a,b) { a+b }\nf.reduce(add, [1,2,3], 0)'), 6)
        self.assertEqual(self.engine.eval('var j = std.language.Python.from("json")\nj.loads("[1,2,3]")[1]'), 2)

    def test_library_symbol_binding(self):
        self.assertEqual(self.engine.eval('''
use std.language.{ Python }
let sqrt = Python.from("math", "sqrt")
sqrt(81)
'''), 9.0)
        self.assertTrue(self.engine.eval('''
use std.language.{ Python }
let isclose = Python.from("math", "isclose")
isclose(1.0, 1.00001, rel_tol=0.001)
'''))
        counter = self.engine.eval('''
use std.language.{ Python }
let Counter = Python.from("collections", "Counter")
Counter("abracadabra")
''')
        self.assertEqual(counter["a"], 5)
        self.assertEqual(self.engine.eval('std.language.Python.from("math", "pi")'), __import__("math").pi)

    def test_library_binding_errors_keep_python_types(self):
        with self.assertRaises(ModuleNotFoundError):
            self.engine.eval('std.language.Python.from("optive_missing_module_on_purpose")')
        with self.assertRaises(AttributeError):
            self.engine.eval('std.language.Python.from("math", "optive_missing_symbol")')

    def test_bound_callback_function(self):
        self.assertEqual(self.engine.eval('''
use std.language.{ Python }
let reduce = Python.from("functools", "reduce")
func sum_items(a, b) { a + b }
reduce(sum_items, [1, 2, 3], 0)
'''), 6)

    def test_library_numeric_objects_in_mutable_bindings(self):
        # Mutable locals can use fused compare-with-integer bytecodes. Those
        # must still dispatch to the foreign object's comparison protocol.
        self.engine.eval('var Decimal = std.language.Python.from("decimal", "Decimal")')
        for expression in ("n == 6", "n < 7", "n <= 6", "n > 5"):
            with self.subTest(expression=expression):
                self.assertTrue(self.engine.eval('var n = Decimal(6)\n' + expression))

    def test_fused_integer_ops_fall_back_to_python_protocols(self):
        from decimal import Decimal
        arithmetic = self.engine.eval('''
func arithmetic(a, b) {
    var out = 7
    out = a * b
    out = (out + 1) % b
    out
}
arithmetic
''')
        self.assertEqual(arithmetic(Decimal(5), Decimal(3)), Decimal(1))
        count = self.engine.eval('''
func count_to(n) {
    var i = 0
    var total = 0
    while (i < n) {
        total = total + i
        i = i + 1
    }
    total
}
count_to
''')
        self.assertEqual(count(Decimal(5)), 10)

    def test_retained_and_cross_thread_callbacks(self):
        f = self.engine.load(OPS).add
        hooks.retain(f)
        self.assertEqual(hooks.call_saved(40, b=2), 42)
        self.assertEqual(hooks.on_thread(f, 20, 22), 42)
        with ThreadPoolExecutor(4) as pool:
            self.assertEqual(list(pool.map(lambda x: f(x, 1), range(40))), list(range(1, 41)))

    def test_native_tasks_can_call_python_callbacks(self):
        parallel=self.engine.eval('''
func compute(n,callback) { callback(n) }
func parallel(callback) {
    let a=go compute(1,callback)
    let b=go compute(2,callback)
    (await a)+(await b)
}
parallel
''')
        self.assertEqual(parallel(lambda n:n*14),42)

    def test_nested_reentry_and_python_exception_identity(self):
        mod = self.engine.load(OPS)
        original = ValueError("same object")
        def fail(_):
            raise original
        try:
            mod.transform([1], fail)
        except ValueError as raised:
            self.assertIs(raised, original)
            self.assertIn("fail", [frame.name for frame in __import__("traceback").extract_tb(raised.__traceback__)])
        else:
            self.fail("Python callback error was lost")
        self.assertEqual(list(mod.transform([1,2], lambda x: mod.add(x, 10))), [11,12])

    def test_shared_containers_and_roundtrip_identity(self):
        identity = self.engine.eval("func identity(value) { value }\nidentity")
        values = [1, 2]
        self.assertIs(identity(values), values)
        own = self.engine.eval("[1,2,3]")
        self.assertIs(identity(own), own)
        own[1] = 42
        self.assertEqual(list(own), [1,42,3])
        self.assertEqual(list(own[::-1]), [3,42,1])
        self.assertEqual(self.engine.eval('var p = std.language.Python.from("builtins")\nlet xs=p.list([1,2,3])\nxs[1]=9\nxs[1]'), 9)

    def test_struct_instances_and_methods(self):
        counter = self.engine.load(OPS).Counter(10)
        self.assertEqual(counter.increment(amount=5), 15)
        counter.value = 40
        self.assertEqual(counter.increment(2), 42)

    def test_python_classes_operators_and_truth(self):
        self.assertEqual(self.engine.eval('var h = std.language.Python.from("hooks")\nlet box=h.Box(value=40)\n(box+2).value'),42)
        self.assertEqual(self.engine.eval('var h = std.language.Python.from("hooks")\n(2+h.Box(40)).value'),42)
        self.assertFalse(self.engine.eval('var h = std.language.Python.from("hooks")\nif (h.Box(0)) { true } else { false }'))

    def test_exact_numbers(self):
        identity = self.engine.eval("func identity(value) { value }\nidentity")
        self.assertEqual(identity(2**200), 2**200)
        self.assertEqual(self.engine.eval("1 / 3"), __import__("fractions").Fraction(1,3))
        self.assertEqual(identity(float("inf")),float("inf"))

    def test_division_and_native_numeric_protocols(self):
        self.assertEqual(self.engine.eval('var h = std.language.Python.from("hooks")\nh.DivisionBox(8)/2'),4.0)
        self.assertEqual(self.engine.eval('var h = std.language.Python.from("hooks")\n8/h.DivisionBox(4)'),2.0)
        value=self.engine.eval('''
struct Numeric {
    var value
    func __div__(self, other) { self.value/other }
    func __rdiv__(self, other) { other/self.value }
    func __neg__(self) { -self.value }
    func __invert__(self) { ~self.value }
    func __and__(self, other) { self.value & other }
    func __rlshift__(self, other) { other << self.value }
}
Numeric(4)
''')
        self.assertEqual(value/2,2)
        self.assertEqual(8/value,2)
        self.assertEqual(-value,-4)
        self.assertEqual(~value,-5)
        self.assertEqual(value & 6,4)
        self.assertEqual(1 << value,16)

    def test_cross_runtime_cycle_collection(self):
        factory = self.engine.load(OPS).capture
        for _ in range(20):
            values=[]
            callback=factory(values)
            values.append(callback)
            ref=weakref.ref(callback)
            del values, callback
            optive.collect()
            gc.collect()
            self.assertIsNone(ref())

    def test_finalizer_resurrection(self):
        saved=[]
        class Item:
            def __del__(self): saved.append(self)
        item=Item()
        callback=self.engine.load(OPS).capture(item)
        item.callback=callback
        ref=weakref.ref(callback)
        del item, callback
        optive.collect()
        self.assertEqual(len(saved),1)
        self.assertIsNotNone(ref())
        saved.clear()
        optive.collect()
        gc.collect()
        self.assertIsNone(ref())

    def test_current_engine_reuses_context(self):
        mod=self.engine.load(OPS)
        out=mod.transform([1], lambda _: optive.current_engine().eval("40+2"))
        self.assertEqual(list(out),[42])

    def test_closed_objects_fail(self):
        f=self.engine.load(OPS).add
        self.engine.close()
        with self.assertRaises(ReferenceError): f(1)

    def test_python_error_is_catchable_in_optive(self):
        value=self.engine.eval('var h = std.language.Python.from("hooks")\ntry { h.fail() } catch (e: PythonError) { e.value }')
        self.assertIsInstance(value,ValueError)
        self.assertEqual(str(value),"original Python failure")

    def test_numpy_when_installed(self):
        try:
            import numpy as np
        except ImportError:
            self.skipTest("NumPy is optional")
        identity=self.engine.eval("func identity(value) { value }\nidentity")
        array=np.arange(5)
        self.assertIs(identity(array),array)
        self.assertEqual(self.engine.eval('var np = std.language.Python.from("numpy")\nlet a=np.array([1,2,3])\nnp.sum(a)'),6)
        for expression in ['6 == n', 'n == 6', '5 < n', 'n > 5', '6 <= n',
                           'n >= 6', '7 > n', '7 >= n', '5 != n']:
            with self.subTest(expression=expression):
                self.assertTrue(self.engine.eval(
                    'var np = std.language.Python.from("numpy")\nvar n=np.sum(np.array([1,2,3]))\n'+expression))

    def test_deep_reentry_and_gc_during_live_callback(self):
        bridge = self.engine.eval('func bounce(n, callback) { if (n == 0) { 42 } else { callback(n-1) } }\nbounce')
        def again(n):
            gc.collect()
            optive.collect()
            return bridge(n, again)
        self.assertEqual(bridge(24, again), 42)

    def test_explicit_container_copies_preserve_cycles_and_aliases(self):
        native = self.engine.eval('[1,2]')
        convert = self.engine.eval('use std.language.{ Python }\nfunc convert(value) { Python.to_python(value) }\nconvert')
        values = convert(native)
        self.assertIs(type(values), list)
        values[0] = 99
        self.assertEqual(native[0], 1)
        reverse = self.engine.eval('use std.language.{ Python }\nfunc convert(value) { Python.to_optive(value) }\nconvert')
        cycle = []
        cycle.append(cycle)
        copied = reverse(cycle)
        self.assertIs(copied[0], copied)
        back = convert(copied)
        self.assertIs(back[0], back)
        obj = {'a': [1], 'b': [2]}
        copied = reverse(obj)
        copied['a'][0] = 7
        self.assertEqual(obj['a'][0], 1)
        self.assertEqual(convert(copied), {'a':[7], 'b':[2]})

    def test_native_exception_roundtrip(self):
        callback = self.engine.eval('do() { throw Exception("native") }')
        with self.assertRaises(optive.OptiveError) as caught:
            callback()
        original = caught.exception.optive_value
        self.assertEqual(original.message, 'native')
        self.assertEqual(caught.exception.optive_traceback.frames[0].func, '<do>')
        identity = self.engine.eval('func call(callback) { try { callback() } catch (e) { e } }\ncall')
        def restore():
            raise caught.exception
        self.assertIs(identity(restore), original)

    def test_close_from_callback_is_rejected_without_poisoning_engine(self):
        transform = self.engine.load(OPS).transform
        with self.assertRaises(optive.OptiveError):
            transform([1], lambda _: self.engine.close())
        self.assertEqual(self.engine.eval('40+2'), 42)

    def test_close_from_callback_thread_is_rejected_without_deadlock(self):
        transform = self.engine.load(OPS).transform
        hooks = __import__('hooks')
        with self.assertRaisesRegex(optive.OptiveError, 'calls are active'):
            transform([1], lambda _: hooks.on_thread(self.engine.close))
        self.assertEqual(self.engine.eval('40+2'),42)

    def test_foreign_print_uses_str_and_propagates_errors(self):
        with self.assertRaisesRegex(ValueError, 'format protocol failure'):
            self.engine.eval('var h = std.language.Python.from("hooks")\nprint(h.BadFormat())')

    def test_python_context_manager_protocol(self):
        self.assertEqual(self.engine.eval('var h = std.language.Python.from("hooks")\nlet ctx=h.Context()\nwith (ctx as value) { value.error=42 }\nctx.error'),42)
        value=self.engine.eval('var h = std.language.Python.from("hooks")\nlet ctx2=h.Context()\nwith (ctx2 as value) { throw ValueError("native") }\nctx2.error')
        self.assertIsInstance(value,ValueError)
        self.assertEqual(value.optive_value.message,'native')
        value=self.engine.eval('var h = std.language.Python.from("hooks")\nlet ctx3=h.Context()\nwith (ctx3) { h.fail() }\nctx3.error')
        self.assertIsInstance(value,ValueError)
        self.assertEqual(str(value),'original Python failure')

    def test_gc_callback_collects_mixed_cycle_without_explicit_collect(self):
        values=[]
        callback=self.engine.load(OPS).capture(values)
        values.append(callback)
        ref=weakref.ref(callback)
        del values, callback
        gc.collect()
        gc.collect()
        self.assertIsNone(ref())

    def test_engine_cycle_without_surviving_object_proxy(self):
        engine=optive.Engine()
        holder=engine.eval('var owner=[none]\nowner')
        holder[0]=engine
        del holder
        optive.collect()
        self.assertEqual(engine.eval('40+2'),42)
        ref=weakref.ref(engine)
        del engine
        optive.collect()
        gc.collect()
        self.assertIsNone(ref())

    def test_generators_and_truth_protocol_errors(self):
        generator=self.engine.eval('gen numbers() { yield 1\nyield 2 }\nnumbers()')
        self.assertEqual(list(generator),[1,2])
        mod=self.engine.load(OPS)
        self.assertEqual(list(mod.transform((x for x in range(3)),lambda x:x+1)),[1,2,3])
        with self.assertRaisesRegex(ValueError,'truth protocol failure'):
            self.engine.eval('var h = std.language.Python.from("hooks")\nif (h.BadTruth()) { 1 } else { 2 }')

    def test_native_context_manager_used_by_python(self):
        manager=self.engine.eval('struct Manager {\nvar error\nfunc __enter__(self) { self }\nfunc __exit__(self,ty,value,tb) { self.error=value\nfalse }\n}\nManager(none)')
        original=ValueError('Python context body')
        try:
            with manager as entered:
                self.assertIs(entered,manager)
                raise original
        except ValueError as error:
            self.assertIs(error,original)
        self.assertIs(manager.error,original)

if __name__ == "__main__": unittest.main()
