#!/usr/bin/env bash
# Tests for retry-runner-shortage.sh. Runs the script against a fake `gh`
# that answers from JSON files and records every POST instead of sending it.
# Needs bash and jq. Run: bash .github/scripts/retry-runner-shortage.test.sh
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script="$here/retry-runner-shortage.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Fake gh: `gh api [-X METHOD] ENDPOINT [-f k=v | -F k=v]... [--jq EXPR] [--silent]`.
# A GET answers from $FIXTURES/<endpoint without query, / as _>.json, or fails
# like gh does when that file is missing. A POST is appended to $CALLS.
mkdir -p "$work/bin"
cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
shift # api
method=GET endpoint= expr=
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method=$2; shift 2 ;;
    -f|-F) shift 2 ;;
    --jq) expr=$2; shift 2 ;;
    --silent) shift ;;
    *) endpoint=$1; shift ;;
  esac
done
if [ "$method" = POST ]; then
  echo "POST $endpoint" >> "$CALLS"
  exit 0
fi
file="$FIXTURES/$(printf '%s' "${endpoint%%\?*}" | tr '/' '_').json"
if [ ! -f "$file" ]; then
  echo "gh: Not Found (HTTP 404)" >&2
  exit 1
fi
if [ -n "$expr" ]; then jq -r "$expr" "$file"; else cat "$file"; fi
EOF
chmod +x "$work/bin/gh"

failures=0
case_dir=

# Starts a case: a new fixture folder for run 100 of workflow 7 on branch
# feat/x in archcorsair/lemonup.
new_case() {
  case_dir="$work/$1"
  mkdir -p "$case_dir/fixtures"
  : > "$case_dir/calls"
  # No newer run by default.
  runs '[{"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]'
}

jobs() { printf '{"jobs": %s}' "$1" > "$case_dir/fixtures/repos_archcorsair_lemonup_actions_runs_100_attempts_1_jobs.json"; }
annotations() { printf '%s' "$2" > "$case_dir/fixtures/repos_archcorsair_lemonup_check-runs_$1_annotations.json"; }
runs() { printf '{"workflow_runs": %s}' "$1" > "$case_dir/fixtures/repos_archcorsair_lemonup_actions_workflows_7_runs.json"; }

not_acquired='[{"annotation_level": "failure", "message": "The job was not acquired by Runner of type hosted even after multiple attempts"}, {"annotation_level": "notice", "message": "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}]'
exit_code='[{"annotation_level": "failure", "message": "Process completed with exit code 1."}]'

# Runs the script for the current case. $1 is the attempt (default 1).
run_script() {
  PATH="$work/bin:$PATH" FIXTURES="$case_dir/fixtures" CALLS="$case_dir/calls" \
    REPO=archcorsair/lemonup RUN_ID=100 RUN_ATTEMPT="${1:-1}" WORKFLOW_ID=7 \
    HEAD_BRANCH=feat/x HEAD_REPO=archcorsair/lemonup EVENT=pull_request \
    bash "$script" > "$case_dir/out" 2>&1
}

# expect NAME EXIT_CODE EXPECTED_POSTS (newline separated, empty for none)
expect() {
  local name=$1 want_exit=$2 want_calls=$3 got_exit=$4
  local got_calls
  got_calls=$(cat "$case_dir/calls")
  if [ "$got_exit" -ne "$want_exit" ] || [ "$got_calls" != "$want_calls" ]; then
    echo "FAIL: $name"
    echo "  exit: want $want_exit, got $got_exit"
    echo "  posts: want [$want_calls], got [$got_calls]"
    sed 's/^/  | /' "$case_dir/out"
    failures=$((failures + 1))
  else
    echo "ok: $name"
  fi
}

new_case one-job-without-runner
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""},
       {"id": 12, "name": "Nix (x86_64-linux)", "conclusion": "success", "runner_name": "GitHub Actions 1"}]'
annotations 11 "$not_acquired"
run_script; expect "one job without a runner is re-run on its own" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case runner-name-null
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": null}]'
annotations 11 "$not_acquired"
run_script; expect "a null runner name counts as no runner" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case two-jobs-without-runner
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""},
       {"id": 13, "name": "Nix (x86_64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 "$not_acquired"
annotations 13 "$not_acquired"
run_script; expect "several jobs without a runner re-run the whole run" 0 "POST repos/archcorsair/lemonup/actions/runs/100/rerun" $?

new_case real-failure
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "failure", "runner_name": "GitHub Actions 2"}]'
annotations 11 "$exit_code"
run_script; expect "a build or test failure is not retried" 0 "" $?

new_case real-failure-and-no-runner
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""},
       {"id": 13, "name": "Nix (x86_64-darwin)", "conclusion": "failure", "runner_name": "GitHub Actions 3"}]'
annotations 11 "$not_acquired"
annotations 13 "$exit_code"
run_script; expect "a run with a real failure is not retried, even with a job without a runner" 0 "" $?

new_case cancelled-without-annotation
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 '[]'
run_script; expect "a job cancelled before it got a runner, without the annotation, is not retried" 0 "" $?

new_case annotation-but-runner
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "failure", "runner_name": "GitHub Actions 4"}]'
annotations 11 "$not_acquired"
run_script; expect "a job that had a runner is not retried, whatever its annotation says" 0 "" $?

new_case newer-run
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 "$not_acquired"
runs '[{"id": 105, "head_repository": {"full_name": "archcorsair/lemonup"}},
       {"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]'
run_script; expect "a run replaced by a newer one is not retried" 0 "" $?

new_case newer-run-from-fork
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 "$not_acquired"
runs '[{"id": 105, "head_repository": {"full_name": "someone/lemonup"}},
       {"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]'
run_script; expect "a newer run of a fork's branch with the same name doesn't block the retry" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case second-attempt
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 "$not_acquired"
run_script 2; expect "a run that was already re-run is not retried again" 0 "" $?

new_case no-failed-jobs
jobs '[{"id": 12, "name": "Nix (x86_64-linux)", "conclusion": "success", "runner_name": "GitHub Actions 1"}]'
run_script; expect "a run with no failed jobs is left alone" 0 "" $?

new_case jobs-request-fails
rm "$case_dir/fixtures/"*
run_script; got=$?; [ "$got" -ne 0 ] && got=1; expect "a failed request for the jobs stops with an error" 1 "" $got

new_case annotations-request-fails
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
run_script; got=$?; [ "$got" -ne 0 ] && got=1; expect "a failed request for annotations stops with an error" 1 "" $got

new_case runs-request-fails
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]'
annotations 11 "$not_acquired"
rm "$case_dir/fixtures/repos_archcorsair_lemonup_actions_workflows_7_runs.json"
run_script; got=$?; [ "$got" -ne 0 ] && got=1; expect "a failed request for newer runs stops with an error" 1 "" $got

if [ "$failures" -gt 0 ]; then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all tests passed"
