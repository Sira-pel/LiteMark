#!/usr/bin/env bash
# Local version of the `test` job in .github/workflows/ci.yml:
#   cargo build
#   cargo test
#   scripts/format-toggle-gate.sh
#   scripts/table-ops-gate.sh
#   cargo clippy --all-targets -- -D warnings
#   scripts/fmt-gate.sh
#
# Differences from that job:
# - The job runs `cargo check --locked` instead of `cargo build`; this script
#   builds, because other kit scripts start target/debug/litemark.
# - fmt-gate.sh stands in for `cargo fmt --check`. A new dirty file, a
#   shifted hunk, or a changed hunk body fails.
# - It does not run scripts/prove-markdown.sh all (the job runs it on pull
#   requests); run that on its own. It skips the non-blocking timing tests.
# - It does not apt-get install. The job's apt list includes libxcb1-dev and
#   libfreetype6-dev. Those packages are not installed here.
# - It runs every step even when an earlier one fails, then exits with
#   ci_fail. GitHub Actions skips later steps after a failure, except the
#   verify-kit gates, which still run once the tests have compiled.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=env.sh
source "${SCRIPT_DIR}/env.sh"

LOG_DIR="${VERIFY_EVIDENCE_DIR}/ci"
mkdir -p "${LOG_DIR}"

run_one() {
  local name="$1"
  shift
  local log="${LOG_DIR}/${name}.log"
  echo "===== ${name}: $* ====="
  set +e
  "$@" >"${log}" 2>&1
  local status=$?
  set -e
  cat "${log}"
  echo "===== ${name} exit=${status} log=${log} ====="
  return "${status}"
}

fail=0
run_one build cargo build || fail=1
run_one test cargo test || fail=1
# Exit 0 from `cargo test` is not a pass. Require one full anchored
# cargo summary line whose passed count is greater than zero. A runner
# that skips the harness (for example runner = "true") exits 0 with no
# such line, and a decoy substring after a zero-passed summary does not
# count.
if ! "${SCRIPT_DIR}/check-test-result.sh" "${LOG_DIR}/test.log"; then
  fail=1
fi

echo "===== format-toggle: scripts/format-toggle-gate.sh ====="
ft_log="${LOG_DIR}/format-toggle-gate.log"
set +e
"${SCRIPT_DIR}/format-toggle-gate.sh" >"${ft_log}" 2>&1
ft_status=$?
set -e
cat "${ft_log}"
echo "===== format-toggle exit=${ft_status} ====="
if [[ "${ft_status}" -ne 0 ]]; then
  fail=1
fi

echo "===== table-ops: scripts/table-ops-gate.sh ====="
to_log="${LOG_DIR}/table-ops-gate.log"
set +e
"${SCRIPT_DIR}/table-ops-gate.sh" >"${to_log}" 2>&1
to_status=$?
set -e
cat "${to_log}"
echo "===== table-ops exit=${to_status} ====="
if [[ "${to_status}" -ne 0 ]]; then
  fail=1
fi

run_one clippy cargo clippy --all-targets -- -D warnings || fail=1

echo "===== fmt: scripts/fmt-gate.sh ====="
fmt_log="${LOG_DIR}/fmt-gate.log"
set +e
"${SCRIPT_DIR}/fmt-gate.sh" >"${fmt_log}" 2>&1
fmt_status=$?
set -e
cat "${fmt_log}"
echo "===== fmt exit=${fmt_status} ====="
if [[ "${fmt_status}" -ne 0 ]]; then
  fail=1
elif ! grep -Fxq 'fmt_gate=pass' "${fmt_log}"; then
  echo "fmt_gate_pass=missing"
  fail=1
fi

echo "ci_fail=${fail}"
exit "${fail}"
