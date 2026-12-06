"""Measure actual boundary costs separately from native-only regression tests."""
import argparse
import json
import os
from pathlib import Path
import statistics
import sys
import timeit


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend",type=Path,required=True)
    parser.add_argument("--iterations",type=int,default=1000)
    parser.add_argument("--output",type=Path,default=Path("target/python-boundary-cost.json"))
    args=parser.parse_args()
    root=Path(__file__).resolve().parents[1]
    os.environ["OPTIVE_PYTHON_BACKEND"]=str(args.backend.resolve())
    sys.path.insert(0,str(root/"python"))
    import optive
    with optive.Engine() as engine:
        empty=engine.eval("do() { none }")
        add=engine.eval("do(a,b) { a+b }")
        callback=engine.eval("do(f) { f() }")
        values=engine.eval("[1,2,3]")
        python_callback=lambda: None
        cases={"empty_call":lambda:empty(),"integer_arguments":lambda:add(1,2),
               "roundtrip_callback":lambda:callback(python_callback),"container_index":lambda:values[1]}
        results={}
        for name,function in cases.items():
            function()
            samples=timeit.repeat(function,number=args.iterations,repeat=7)
            row={"median_us":statistics.median(samples)*1e6/args.iterations,
                 "min_us":min(samples)*1e6/args.iterations,"samples_s":samples}
            results[name]=row
            print(f'{name:24} median {row["median_us"]:.3f} us/call',flush=True)
        args.output.parent.mkdir(parents=True,exist_ok=True)
        args.output.write_text(json.dumps(results,indent=2),encoding="utf-8")


if __name__=="__main__": main()
