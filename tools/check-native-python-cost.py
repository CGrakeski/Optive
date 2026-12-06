"""Pair pre-change and candidate native-only CLI workloads (no Python imports).

Build both with the same toolchain and release profile first. This measures
process startup plus each workload; use benches/language_compare.rs as well to
separate VM execution from process startup and compilation. A positive paired
confidence interval flags a regression for investigation, not automatic acceptance.
"""
import argparse
import json
import math
import os
from pathlib import Path
import random
import statistics
import subprocess
import time

def critical_99(n):
    # Two-sided Student t values, conservatively rounded by degrees of freedom.
    df=n-1
    values={1:63.657,2:9.925,3:5.841,4:4.605,5:4.033,6:3.708,7:3.5,8:3.356,9:3.25,10:3.17,15:2.948,20:2.846,30:2.756,60:2.662}
    return next((v for k,v in sorted(values.items(),reverse=True) if df>=k),63.657)


CASES = {
    "startup": None,
    "fresh_vm": "none",
    "integers": "var x=0\nloop (3000000) { x=x+1 }\nprint(x)",
    "variable_bound": "func count(n) { var i=0\nwhile(i<n) { i=i+1 }\ni }\nprint(count(2000000))",
    "modular_loop": "func simulate(seed,rounds) { var state=seed\nvar checksum=0\nvar i=0\nwhile(i<rounds) { state=(state*48271)%2147483647\nchecksum=(checksum+state)%1000000007\ni=i+1 }\nchecksum }\nprint(simulate(1,500000))",
    # Fractional values use exact rationals; keep the denominator bounded.
    "rational_loop": "func work(n) { var i=0\nvar x=0.5\nwhile(i<n) { x=x+1\ni=i+1 }\nx }\nprint(work(30000))",
    "closure_loop": "func work(n) { var x=1\nfunc advance() { x=(x*3)%97 }\nloop(n) { advance() }\nx }\nprint(work(100000))",
    "calls": "func add(x) { x+1 }\nvar x=0\nloop (1000000) { x=add(x) }\nprint(x)",
    "recursion": "func fib(n) { if (n<2) { n } else { fib(n-1)+fib(n-2) } }\nprint(fib(27))",
    # Isolate dictionary operations; allocation-heavy cycle collection has its
    # own case, and Criterion separately covers list construction and traversal.
    "containers": 'var values={}\nfor (x in std.math.range(10000)) { values[text.(x)]=x+1 }\nprint(len(values))',
    "text": 'let values=[text.(x) for (x in std.math.range(10000))]\nprint(len(std.text.join(",",values)))',
    "exceptions": 'var n=0\nloop (30000) { try { throw ValueError("x") } catch (e) { n=n+1 } }\nprint(n)',
    "gc": 'loop (5000) { var a=[]\na.append(a) }\ngc()\nprint(42)',
    "scheduler": 'func work(n) { var s=0\nloop (n) { s=s+1 }\ns }\nlet a=go work(1000000)\nlet b=go work(1000000)\nprint((await a)+(await b))',
}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before",type=Path,required=True)
    parser.add_argument("--after",type=Path,required=True)
    parser.add_argument("--pairs",type=int,default=30)
    parser.add_argument("--case",action="append",choices=CASES)
    parser.add_argument("--output",type=Path,default=Path("target/python-native-cost.json"))
    parser.add_argument("--skip-cli",action="store_true")
    parser.add_argument("--criterion-before",type=Path)
    parser.add_argument("--criterion-after",type=Path)
    parser.add_argument("--criterion-pairs",type=int,default=6)
    parser.add_argument("--criterion-filter",help="optional Criterion benchmark name filter")
    parser.add_argument("--fail-on-regression",action="store_true",
                        help="exit nonzero when a paired 99%% interval is entirely above zero")
    args=parser.parse_args()
    if args.pairs < 2 or args.criterion_pairs < 2:
        parser.error("paired confidence intervals require at least two pairs")
    env=dict(os.environ,OPTIVE_WORKERS="1",OPTIVE_PYTHON="__python_must_not_be_probed__",OPTIVE_PYTHON_BACKEND="__backend_must_not_be_loaded__")
    rng=random.Random(719)
    result={"before":str(args.before.resolve()),"after":str(args.after.resolve()),"pairs":args.pairs,"cases":{}}
    for name in ([] if args.skip_cli else args.case or CASES):
        code=CASES[name]
        env["OPTIVE_WORKERS"]="4" if name=="scheduler" else "1"
        commands={key:[str(path.resolve()),*( ["--version"] if code is None else ["-c",code])]
                  for key,path in (("before",args.before),("after",args.after))}
        expected=None
        def measure(key):
            nonlocal expected
            start=time.perf_counter_ns()
            proc=subprocess.run(commands[key],env=env,capture_output=True,timeout=120,check=True)
            elapsed=(time.perf_counter_ns()-start)/1e6
            output=proc.stdout.strip()
            if expected is None: expected=output
            assert output==expected,(name,key,output,expected)
            return elapsed
        for _ in range(3):
            measure("before"); measure("after")
        samples=[]
        for _ in range(args.pairs):
            order=["before","after"]; rng.shuffle(order)
            sample={key:measure(key) for key in order}
            samples.append(sample)
        ratios=[math.log(s["after"]/s["before"]) for s in samples]
        mean=statistics.mean(ratios)
        margin=critical_99(len(ratios))*statistics.stdev(ratios)/math.sqrt(len(ratios))
        interval=[100*math.expm1(mean-margin),100*math.expm1(mean+margin)]
        row={"median_before_ms":statistics.median(s["before"] for s in samples),
             "median_after_ms":statistics.median(s["after"] for s in samples),
             "paired_change_percent":100*math.expm1(mean),"paired_99pct_interval":interval,"samples":samples}
        result["cases"][name]=row
        print(f'{name:12} {row["median_before_ms"]:9.3f} -> {row["median_after_ms"]:9.3f} ms; '
              f'paired {row["paired_change_percent"]:+.2f}% [{interval[0]:+.2f}%, {interval[1]:+.2f}%]',flush=True)
        args.output.parent.mkdir(parents=True,exist_ok=True)
        args.output.write_text(json.dumps(result,indent=2),encoding="utf-8")
    if args.criterion_before and args.criterion_after:
        root=Path(__file__).resolve().parents[1]
        criterion={}
        run_id=time.time_ns()
        for pair in range(args.criterion_pairs):
            order=["before","after"]; rng.shuffle(order)
            for key in order:
                executable=args.criterion_before if key=="before" else args.criterion_after
                label=f"bridge-{run_id}-pair-{pair}-{key}"
                with (args.output.parent / f"{label}.log").open("w",encoding="utf-8") as log:
                    subprocess.run([str(executable.resolve()),"--bench","--noplot","--sample-size","10",
                                    "--warm-up-time","0.1","--measurement-time","0.5","--save-baseline",label,*([args.criterion_filter] if args.criterion_filter else [])],
                                   cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=300)
                for estimate in (root/"target/criterion").glob(f"*/{label}/estimates.json"):
                    values=json.loads(estimate.read_text(encoding="utf-8"))
                    criterion.setdefault(estimate.parent.parent.name,{"before":[],"after":[]})[key].append(values["mean"]["point_estimate"])
            print(f"Criterion paired run {pair+1}/{args.criterion_pairs} complete",flush=True)
        result["criterion"]={}
        for name,values in criterion.items():
            ratios=[math.log(after/before) for before,after in zip(values["before"],values["after"])]
            mean=statistics.mean(ratios)
            margin=critical_99(len(ratios))*statistics.stdev(ratios)/math.sqrt(len(ratios))
            interval=[100*math.expm1(mean-margin),100*math.expm1(mean+margin)]
            row={"paired_change_percent":100*math.expm1(mean),"paired_99pct_interval":interval,"mean_ns":values}
            result["criterion"][name]=row
            print(f'{name:44} {row["paired_change_percent"]:+.2f}% [{interval[0]:+.2f}%, {interval[1]:+.2f}%]',flush=True)
        args.output.write_text(json.dumps(result,indent=2),encoding="utf-8")
    regressions=[name for group in (result["cases"],result.get("criterion",{}))
                 for name,row in group.items() if row["paired_99pct_interval"][0] > 0]
    if regressions:
        print("Regression signals requiring investigation: "+", ".join(regressions),flush=True)
        if args.fail_on_regression:
            raise SystemExit(1)


if __name__=="__main__": main()
