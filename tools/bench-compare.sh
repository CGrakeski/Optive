#!/usr/bin/env bash
# 性能回归对比：在 base 提交与当前工作树上各跑一次 Criterion 基准并对比。
#
# 用法：
#   tools/bench-compare.sh [base-ref]      # 默认 base = origin/main
#
# 依赖：已安装 cargo + Criterion。当前工作树可以保持脏状态：脚本使用临时
# detached worktree 运行 base，不会 stash、checkout 或修改当前工作树。
# 输出：Criterion 的 --save-baseline base / --baseline base 对比报告。

set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
BASE="${1:-origin/main}"
BENCHES="${BENCHES:-}"   # 可选：限定 bench 名称，如 "fib\\(30\\)" 或 "primes"
BASE_SHA="$(git -C "$ROOT" rev-parse --verify "${BASE}^{commit}")"

if ! git -C "$ROOT" diff --quiet || ! git -C "$ROOT" diff --cached --quiet; then
  echo "==> 注意：当前工作树有未提交改动；这些改动只用于第二轮 HEAD 工作树基准。" >&2
fi

# 共用同一个 Criterion 输出目录，base 与工作树才可比较。
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
case "$TARGET_DIR" in
  /*|[A-Za-z]:/*|[A-Za-z]:\\*) ;;
  *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac

TMP_ROOT="${TMPDIR:-${TEMP:-${TMP:-/tmp}}}"
BASE_TREE="$(mktemp -d "$TMP_ROOT/optive-bench-base.XXXXXX")"

cleanup() {
  git -C "$ROOT" worktree remove --force "$BASE_TREE" >/dev/null 2>&1 || true
  rm -rf "$BASE_TREE"
}
trap cleanup EXIT

echo "==> 性能回归对比：base=$BASE ($BASE_SHA)  HEAD=当前工作树"
echo "==> 临时 base worktree：$BASE_TREE"
echo "==> 共用 Cargo target 目录：$TARGET_DIR"

git -C "$ROOT" worktree add --detach "$BASE_TREE" "$BASE_SHA" >/dev/null

# 1. 在 base 的临时 worktree 上运行，保存为 Criterion baseline。
echo "==> [1/2] 在 $BASE 上构建并运行基准（保存为 baseline base）..."
(
  cd "$BASE_TREE"
  CARGO_TARGET_DIR="$TARGET_DIR" cargo bench --bench optive -- $BENCHES --save-baseline base
)

# 2. 在当前工作树上运行，并与刚才的 baseline 对比。
echo "==> [2/2] 在当前工作树上运行基准（对比 baseline base）..."
(
  cd "$ROOT"
  CARGO_TARGET_DIR="$TARGET_DIR" cargo bench --bench optive -- $BENCHES --baseline base
)

echo "==> 完成。回归（regressed）项会在上方报告中标记；当前工作树未被脚本修改。"
