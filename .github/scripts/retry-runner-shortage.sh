#!/usr/bin/env bash
set -euo pipefail

# Called by .github/workflows/retry-runner-shortage.yml after a Nix or Release
# run failed, with REPO, RUN_ID, WORKFLOW_ID, HEAD_BRANCH, HEAD_REPO and
# CREATED_AT from that run. Re-runs it once, only when every job that didn't
# pass is one GitHub never gave a hosted runner. Tested by
# retry-runner-shortage.test.sh.
#
# Branch and job names come from the run and may come from a fork, so they
# are never printed or parsed here; only numeric ids are.

hosted_shortage="The job was not acquired by Runner of type hosted even after multiple attempts"

# Stops unless $1 is a whole number, so an odd answer never reads as a count.
count() {
  if ! [[ "$1" =~ ^[0-9]+$ ]]; then
    echo "GitHub gave an answer that couldn't be read, so nothing is retried." >&2
    exit 1
  fi
  echo "$1"
}

if [ -z "$HEAD_BRANCH" ]; then
  echo "The run has no branch, so it is not retried."
  exit 0
fi

# The run as it is now: a person may have re-run it since it failed.
run=$(gh api "repos/$REPO/actions/runs/$RUN_ID")
attempt=$(jq -r '.run_attempt' <<< "$run")
status=$(jq -r '.status' <<< "$run")
if [ "$attempt" != "1" ] || [ "$status" != "completed" ]; then
  echo "Run $RUN_ID is on attempt $attempt ($status), so it is not retried."
  exit 0
fi

jobs=$(gh api "repos/$REPO/actions/runs/$RUN_ID/attempts/1/jobs?per_page=100")
total=$(count "$(jq '.total_count // (.jobs | length)' <<< "$jobs")")
if [ "$total" -gt 100 ]; then
  echo "Run $RUN_ID has more than 100 jobs, so it is not retried."
  exit 0
fi

# Every job that didn't pass: id, conclusion, and whether it had a runner.
rows=$(jq -r '.jobs[]
  | select(.conclusion != "success" and .conclusion != "skipped" and .conclusion != "neutral")
  | "\(.id) \(.conclusion // "none") \(if (.runner_name // "") == "" then "no-runner" else "runner" end)"' <<< "$jobs")
if [ -z "$rows" ]; then
  echo "No failed jobs found."
  exit 0
fi

not_acquired=()
while read -r job_id conclusion runner; do
  if [ "$conclusion" != "cancelled" ] || [ "$runner" != "no-runner" ]; then
    echo "Job $job_id ended as $conclusion ($runner), so the run is not retried."
    exit 0
  fi
  annotations=$(gh api "repos/$REPO/check-runs/$job_id/annotations" < /dev/null)
  shortage=$(count "$(jq --arg msg "$hosted_shortage" \
    '[.[] | select(.annotation_level == "failure" and .message == $msg)] | length' <<< "$annotations")")
  if [ "$shortage" -eq 0 ]; then
    echo "Job $job_id was cancelled for another reason, so the run is not retried."
    exit 0
  fi
  echo "Job $job_id never got a hosted runner."
  not_acquired+=("$job_id")
done <<< "$rows"

# A newer run of this workflow for the same branch, from any event, replaces
# this one. Re-running the old one would put it back in the concurrency group
# and could cancel the newer run. Only runs created since this one are
# listed. Checked last to keep the gap before the re-run short.
runs=$(gh api -X GET "repos/$REPO/actions/workflows/$WORKFLOW_ID/runs" \
  -f branch="$HEAD_BRANCH" -f created=">=$CREATED_AT" -F per_page=100)
newer=$(count "$(jq --argjson id "$RUN_ID" --arg repo "$HEAD_REPO" \
  '[.workflow_runs[] | select(.id > $id and (.head_repository.full_name // "") == $repo)] | length' <<< "$runs")")
if [ "$newer" -gt 0 ]; then
  echo "A newer run exists for the same branch, so run $RUN_ID is not retried."
  exit 0
fi

# Re-running one job also re-runs the jobs that need it. Only one job per
# attempt can be re-run on its own, so several go through "re-run failed
# jobs", which leaves the jobs that passed alone.
if [ "${#not_acquired[@]}" -eq 1 ]; then
  echo "Re-running job ${not_acquired[0]}."
  gh api -X POST "repos/$REPO/actions/jobs/${not_acquired[0]}/rerun" --silent
else
  echo "Re-running the ${#not_acquired[@]} jobs of run $RUN_ID that never got a runner."
  gh api -X POST "repos/$REPO/actions/runs/$RUN_ID/rerun-failed-jobs" --silent
fi
