#!/usr/bin/env bash
# Tests for retry-runner-shortage.sh. Runs the script against a fake `gh`
# that answers from JSON files and records every request instead of sending
# it. Needs bash 4 and jq. Run: bash .github/scripts/retry-runner-shortage.test.sh
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script="$here/retry-runner-shortage.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Fake gh: `gh api [-X METHOD] ENDPOINT [-f k=v | -F k=v]... [--silent]`.
# Without -X it is a GET, or a POST when fields are given, as with the real gh.
# A GET is logged to $GETS with its fields and answered from
# $FIXTURES/<endpoint without query, / as _>.json, or fails like gh does when
# that file is missing. A POST is logged to $CALLS and sends nothing; with
# FAIL_POST set it then fails like a refused request.
mkdir -p "$work/bin"
cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
shift # api
method= endpoint= fields=
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method=$2; shift 2 ;;
    -f|-F) fields="$fields $2"; shift 2 ;;
    --silent) shift ;;
    *) endpoint=$1; shift ;;
  esac
done
# Like the real gh, fields without -X make the request a POST.
if [ -z "$method" ]; then
  if [ -n "$fields" ]; then method=POST; else method=GET; fi
fi
if [ "$method" = POST ]; then
  echo "POST $endpoint$fields" >> "$CALLS"
  if [ -n "${FAIL_POST:-}" ]; then
    echo "gh: Resource not accessible by integration (HTTP 403)" >&2
    exit 1
  fi
  exit 0
fi
echo "GET $endpoint$fields" >> "$GETS"
file="$FIXTURES/$(printf '%s' "${endpoint%%\?*}" | tr '/' '_').json"
if [ ! -f "$file" ]; then
  echo "gh: Not Found (HTTP 404)" >&2
  exit 1
fi
cat "$file"
EOF
chmod +x "$work/bin/gh"

failures=0
case_dir=
fixtures=

# Starts a case: run 100 of workflow 7 (nix.yml) on branch feat/x in
# archcorsair/lemonup, completed on its first attempt, with no newer run.
new_case() {
  case_dir="$work/$1"
  head_repo=archcorsair/lemonup
  workflow_path=.github/workflows/nix.yml
  fail_post=
  fixtures="$case_dir/fixtures"
  mkdir -p "$fixtures"
  : > "$case_dir/calls"
  : > "$case_dir/gets"
  run_state '{"id": 100, "run_attempt": 1, "status": "completed", "conclusion": "failure"}'
  runs '[{"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]'
}

run_state() { printf '%s' "$1" > "$fixtures/repos_archcorsair_lemonup_actions_runs_100.json"; }
jobs() { printf '{"total_count": %s, "jobs": %s}' "${2:-0}" "$1" > "$fixtures/repos_archcorsair_lemonup_actions_runs_100_attempts_1_jobs.json"; }
annotations() { printf '%s' "$2" > "$fixtures/repos_archcorsair_lemonup_check-runs_$1_annotations.json"; }
runs() { printf '{"total_count": %s, "workflow_runs": %s}' "${2:-1}" "$1" > "$fixtures/repos_archcorsair_lemonup_actions_workflows_7_runs.json"; }

shortage='[{"annotation_level": "failure", "message": "The job was not acquired by Runner of type hosted even after multiple attempts"}, {"annotation_level": "notice", "message": "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}]'
self_hosted='[{"annotation_level": "failure", "message": "The job was not acquired by Runner of type self-hosted even after multiple attempts"}]'
exit_code='[{"annotation_level": "failure", "message": "Process completed with exit code 1."}]'

no_runner() { printf '{"id": %s, "name": "%s", "conclusion": "%s", "runner_name": ""}' "$1" "$2" "${3:-cancelled}"; }
with_runner() { printf '{"id": %s, "name": "%s", "conclusion": "%s", "runner_name": "GitHub Actions 7"}' "$1" "$2" "$3"; }
passed='{"id": 12, "name": "Nix (x86_64-linux)", "conclusion": "success", "runner_name": "GitHub Actions 1"}'

# Runs the script for the current case. $1 overrides HEAD_BRANCH.
run_script() {
  PATH="$work/bin:$PATH" FIXTURES="$fixtures" CALLS="$case_dir/calls" GETS="$case_dir/gets" \
    FAIL_POST="$fail_post" REPO=archcorsair/lemonup RUN_ID=100 WORKFLOW_ID=7 WORKFLOW_PATH="$workflow_path" \
    HEAD_BRANCH="${1-feat/x}" HEAD_REPO="$head_repo" CREATED_AT=2026-12-02T09:46:55Z \
    bash "$script" > "$case_dir/out" 2>&1
}

# expect NAME EXIT_CODE EXPECTED_POSTS GOT_EXIT [TEXT THE OUTPUT MUST HOLD]
expect() {
  local name=$1 want_exit=$2 want_calls=$3 got_exit=$4 want_text=${5:-}
  local got_calls
  got_calls=$(cat "$case_dir/calls")
  [ "$got_exit" -ne 0 ] && got_exit=1
  if [ "$got_exit" -ne "$want_exit" ] || [ "$got_calls" != "$want_calls" ] ||
    { [ -n "$want_text" ] && ! grep -qF -- "$want_text" "$case_dir/out"; }; then
    [ -n "$want_text" ] && echo "  output must hold: $want_text"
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
jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), $passed]" 2
annotations 11 "$shortage"
run_script; expect "one job without a runner is re-run on its own" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case runner-name-null
jobs '[{"id": 11, "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": null}]' 1
annotations 11 "$shortage"
run_script; expect "a null runner name counts as no runner" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case two-jobs-without-runner
jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), $(no_runner 13 'Nix (x86_64-darwin)'), $passed]" 3
annotations 11 "$shortage"
annotations 13 "$shortage"
run_script; expect "several jobs without a runner re-run the whole run" 0 "POST repos/archcorsair/lemonup/actions/runs/100/rerun" $?

new_case passed-skipped-neutral
jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), $passed, $(with_runner 14 'Lint' neutral), $(no_runner 15 'Publish' skipped)]" 4
annotations 11 "$shortage"
run_script; expect "jobs that passed, were skipped or ended neutral don't block the retry" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case no-conclusion
jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), {\"id\": 13, \"name\": \"Nix (x86_64-darwin)\", \"conclusion\": null, \"runner_name\": \"\"}]" 2
annotations 11 "$shortage"
run_script; expect "a job without a conclusion is not retried" 0 "" $? "ended as none (no-runner)"

new_case query-fields
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
run_script; got=$?
if ! grep -qx "GET repos/archcorsair/lemonup/actions/workflows/7/runs branch=feat/x created=>=2026-12-02T09:46:55Z per_page=100" "$case_dir/gets"; then
  echo "  gets were:"; sed 's/^/  | /' "$case_dir/gets"
  got=2
fi
expect "newer runs are looked up by branch and creation time, from any event" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $got

new_case run-read-last
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
run_script; got=$?
if [ "$(tail -n 1 "$case_dir/gets")" != "GET repos/archcorsair/lemonup/actions/runs/100" ]; then
  echo "  gets were:"; sed 's/^/  | /' "$case_dir/gets"
  got=2
fi
expect "the run's attempt is read last, just before the re-run" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $got

new_case real-failure
jobs "[$(with_runner 11 'Nix (aarch64-darwin)' failure)]" 1
annotations 11 "$exit_code"
run_script; expect "a build or test failure is not retried" 0 "" $? "ended as failure (runner)"

new_case real-failure-and-no-runner
jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), $(with_runner 13 'Nix (x86_64-darwin)' failure)]" 2
annotations 11 "$shortage"
annotations 13 "$exit_code"
run_script; expect "a real failure next to a job without a runner is not retried" 0 "" $? "ended as failure (runner)"

for c in timed_out startup_failure action_required stale; do
  new_case "other-conclusion-$c"
  jobs "[$(no_runner 11 'Nix (aarch64-darwin)'), $(with_runner 13 'Nix (x86_64-darwin)' "$c")]" 2
  annotations 11 "$shortage"
  run_script; expect "a job that ended as $c is not retried" 0 "" $? "ended as $c (runner)"
done

new_case failure-without-runner
jobs "[$(no_runner 11 'Nix (aarch64-darwin)' failure)]" 1
annotations 11 "$shortage"
run_script; expect "a failed (not cancelled) job is not retried, even with the annotation" 0 "" $? "ended as failure (no-runner)"

new_case cancelled-without-annotation
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 '[]'
run_script; expect "a job cancelled before it got a runner, without the annotation, is not retried" 0 "" $? "cancelled for another reason"

new_case self-hosted
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$self_hosted"
run_script; expect "a job waiting for a self-hosted runner is not retried" 0 "" $? "cancelled for another reason"

new_case notice-only
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 '[{"annotation_level": "notice", "message": "The job was not acquired by Runner of type hosted even after multiple attempts"}]'
run_script; expect "the message as a notice, not a failure, is not enough" 0 "" $? "cancelled for another reason"

new_case annotation-but-runner
jobs "[$(with_runner 11 'Nix (aarch64-darwin)' cancelled)]" 1
annotations 11 "$shortage"
run_script; expect "a job that had a runner is not retried, whatever its annotation says" 0 "" $? "ended as cancelled (runner)"

new_case newer-run
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
runs '[{"id": 105, "head_repository": {"full_name": "archcorsair/lemonup"}},
       {"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]' 2
run_script; expect "a run replaced by a newer one is not retried" 0 "" $? "A newer run exists"

new_case older-run
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
runs '[{"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}},
       {"id": 99, "head_repository": {"full_name": "archcorsair/lemonup"}}]' 2
run_script; expect "an older run of the same branch doesn't block the retry" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case too-many-runs
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
runs '[{"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]' 101
run_script; expect "more than 100 runs since this one is not retried" 0 "" $? "More than 100 runs"

new_case newer-run-from-fork
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
runs '[{"id": 105, "head_repository": {"full_name": "someone/lemonup"}},
       {"id": 100, "head_repository": {"full_name": "archcorsair/lemonup"}}]' 2
run_script; expect "a newer run of a fork's branch with the same name doesn't block the retry" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case rerun-since
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
run_state '{"id": 100, "run_attempt": 2, "status": "completed", "conclusion": "success"}'
run_script; expect "a run someone re-ran since it failed is not retried again" 0 "" $? "is on attempt 2"

new_case rerun-in-progress
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
run_state '{"id": 100, "run_attempt": 1, "status": "queued", "conclusion": null}'
run_script; expect "a run that isn't completed is not retried" 0 "" $? "(queued)"

new_case too-many-jobs
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 101
annotations 11 "$shortage"
run_script; expect "a run with more than 100 jobs is not retried" 0 "" $? "more than 100 jobs"

new_case no-branch
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
run_script ""; expect "a run without a branch is not retried" 0 "" $? "has no branch"

new_case no-head-repo
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
head_repo=
run_script; expect "a run whose fork was deleted is not retried" 0 "" $? "repository is gone"

new_case release-path
jobs "[$(no_runner 11 'Build (aarch64-apple-darwin)')]" 1
annotations 11 "$shortage"
workflow_path=.github/workflows/release.yml
run_script; expect "a Release run is retried like a Nix run" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case other-path-case
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
workflow_path=.github/workflows/Nix.yml
run_script; expect "a workflow file whose name only differs in case is not retried" 0 "" $? "not from nix.yml or release.yml"

new_case odd-job-id
jobs '[{"id": "11x", "name": "Nix (aarch64-darwin)", "conclusion": "cancelled", "runner_name": ""}]' 1
annotations 11x "$shortage"
run_script; expect "a job id that isn't a number stops with an error" 1 "" $?

new_case no-failed-jobs
jobs "[$passed]" 1
run_script; expect "a run with no failed jobs is left alone" 0 "" $? "No failed jobs found"

new_case odd-job-name
jobs "[{\"id\": 11, \"name\": \"Nix\\n12 cancelled no-runner|x\", \"conclusion\": \"cancelled\", \"runner_name\": \"\"}]" 1
annotations 11 "$shortage"
run_script; expect "a job name with a line break and separators doesn't change what is read" 0 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

new_case blank-jobs
printf ' ' > "$fixtures/repos_archcorsair_lemonup_actions_runs_100_attempts_1_jobs.json"
run_script; expect "a blank answer for the jobs stops with an error, not a retry" 1 "" $?

new_case blank-annotations
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
printf ' ' > "$fixtures/repos_archcorsair_lemonup_check-runs_11_annotations.json"
run_script; expect "a blank answer for annotations stops with an error, not a retry" 1 "" $?

new_case blank-runs
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
printf ' ' > "$fixtures/repos_archcorsair_lemonup_actions_workflows_7_runs.json"
run_script; expect "a blank answer for newer runs stops with an error, not a retry" 1 "" $?

new_case blank-run
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
printf ' ' > "$fixtures/repos_archcorsair_lemonup_actions_runs_100.json"
run_script; expect "a blank answer for the run stops with an error, not a retry" 1 "" $?

new_case run-request-fails
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
rm "$fixtures/repos_archcorsair_lemonup_actions_runs_100.json"
run_script; expect "a failed request for the run stops with an error" 1 "" $?

new_case jobs-request-fails
run_script; expect "a failed request for the jobs stops with an error" 1 "" $?

new_case annotations-request-fails
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
run_script; expect "a failed request for annotations stops with an error" 1 "" $?

new_case runs-request-fails
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
rm "$fixtures/repos_archcorsair_lemonup_actions_workflows_7_runs.json"
run_script; expect "a failed request for newer runs stops with an error" 1 "" $?

new_case rerun-request-fails
jobs "[$(no_runner 11 'Nix (aarch64-darwin)')]" 1
annotations 11 "$shortage"
fail_post=1
run_script; expect "a refused re-run makes the step fail" 1 "POST repos/archcorsair/lemonup/actions/jobs/11/rerun" $?

if [ "$failures" -gt 0 ]; then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all tests passed"
