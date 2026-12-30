#!/usr/bin/env bash
# Compares the editor's speed on this branch with another commit, so a
# refactor can show that it didn't slow anything down.
#
#   scripts/speed-check.sh [base]      base is origin/main unless given
#
# Both are built in release mode and take turns, because one computer's speed
# drifts from minute to minute. For each timing it prints the median and the
# slowest round of each side. A timing fails when this branch's median is
# more than 5 % slower than the base's slowest round. Exit code 1 then.
#
# ROUNDS=8 runs more rounds (default 4). Close other programs first. The
# timings come from tests that draw without a real window; for the whole app,
# run `litemark --speed-test` from both release builds as well.
set -euo pipefail

root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$root"
base="$(git rev-parse --verify "${1:-origin/main}^{commit}")"
rounds="${ROUNDS:-4}"
if ! [[ "$rounds" =~ ^[1-9][0-9]*$ ]]; then
  echo "ROUNDS must be a whole number above 0" >&2
  exit 2
fi

# Kept between runs, so only the first one builds every package twice.
work="$root/target/speed-check"
mkdir -p "$work"
tree="$work/base"
if [[ -e "$tree/.git" ]]; then
  git -C "$tree" checkout --quiet --detach --force "$base"
else
  git worktree prune
  git worktree add --quiet --detach "$tree" "$base"
fi

benches=(
  app::viewport_culling_tests::bench_large_note_redraw
  markdown::parser::incremental_tests::bench_apply_edit_at_top_of_a_large_note
  markdown::parser::incremental_tests::bench_typing_realistic_large_note
  ui::code_colors::tests::typing_in_a_2000_line_block_stays_within_budget
)

# Builds the tests of the checkout in $1 into $2 and prints the program's path.
build() {
  (cd "$1" && CARGO_TARGET_DIR="$2" cargo test --release --no-run --message-format=json) |
    python3 -I -c '
import json, sys
found = None
for line in sys.stdin:
    if line.startswith("{"):
        message = json.loads(line)
        if message.get("executable") and message["target"]["name"] == "litemark":
            found = message["executable"]
if not found:
    sys.exit("no test program was built")
print(found)'
}

echo "base   $(git log -1 --format='%h %s' "$base")"
changed=""
[[ -n "$(git status --porcelain --untracked-files=no)" ]] && changed=" + changes not committed"
echo "branch $(git log -1 --format='%h %s')$changed"
echo "building both (the first time takes several minutes)..."
base_bin="$(build "$tree" "$work/base-target")"
branch_bin="$(build "$root" "$work/branch-target")"

# Runs every benchmark in $1 (one side's program), adding to the file $2.
measure() {
  local out
  out="$("$1" --ignored --exact --nocapture --test-threads=1 "${benches[@]}" 2>&1)" || {
    printf '%s\n' "$out" >&2
    echo "a benchmark failed in $1" >&2
    exit 2
  }
  # A renamed benchmark would otherwise just be left out.
  if ! grep -q "^test result: ok. ${#benches[@]} passed" <<<"$out"; then
    printf '%s\n' "$out" >&2
    echo "expected ${#benches[@]} benchmarks to run in $1; were some renamed?" >&2
    exit 2
  fi
  printf '%s\n' "$out" >>"$2"
}

: >"$work/base.log"
: >"$work/branch.log"
for ((round = 1; round <= rounds; round++)); do
  echo "round $round of $rounds"
  # Whichever goes first finds a cooler processor, so they swap.
  if ((round % 2)); then
    measure "$base_bin" "$work/base.log"
    measure "$branch_bin" "$work/branch.log"
  else
    measure "$branch_bin" "$work/branch.log"
    measure "$base_bin" "$work/base.log"
  fi
done

python3 -I - "$work/base.log" "$work/branch.log" <<'PYTHON'
import re, sys
from statistics import median

# How much slower than the base's slowest round still counts as noise.
MARGIN = 1.05
UNITS = {"ns": 1e-6, "µs": 1e-3, "ms": 1.0, "s": 1000.0}
TIME = re.compile(r"(?<![\w.])(\d+(?:\.\d+)?)(ns|µs|ms|s)\b")


def timings(path):
    """Every timing the benchmarks printed, in ms, by what it measures."""
    found = {}
    for line in open(path, encoding="utf-8"):
        line = re.sub(r"^test \S+ \.\.\. ", "", line.strip())
        line = re.sub(r" \(total [^)]*\)", "", line)
        end = 0
        subject = ""
        for match in TIME.finditer(line):
            words = line[end : match.start()].strip(" ,=:")
            if ":" in words:
                subject, words = (part.strip() for part in words.split(":", 1))
            end = match.end()
            name = re.sub(r"\s+", " ", f"{subject}: {words}" if subject else words)
            value = float(match[1]) * UNITS[match[2]]
            found.setdefault(name, []).append(value)
    return found


def show(ms):
    return f"{ms:.2f} ms" if ms >= 1 else f"{ms * 1000:.1f} µs"


base, branch = (timings(path) for path in sys.argv[1:])
if not base or base.keys() != branch.keys():
    print("the two sides measured different things:", file=sys.stderr)
    print(sorted(base.keys() ^ branch.keys()), file=sys.stderr)
    sys.exit(2)

width = max(map(len, base))
print(f"\n{'':{width}}  {'base median / slowest':>23}  {'branch median / slowest':>23}  change")
slower = []
for name, old in base.items():
    new = branch[name]
    bad = median(new) > max(old) * MARGIN
    if bad:
        slower.append(name)
    print(
        f"{name:{width}}  {show(median(old)):>11}/{show(max(old)):>11}"
        f"  {show(median(new)):>11}/{show(max(new)):>11}"
        f"  {median(new) / median(old) - 1:+6.1%}{'  SLOWER' if bad else ''}"
    )
if slower:
    print(f"\n{len(slower)} of {len(base)} timings are more than 5 % slower than the base's slowest round.")
    sys.exit(1)
print(f"\nNone of the {len(base)} timings is more than 5 % slower than the base's slowest round.")
PYTHON
