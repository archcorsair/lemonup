#!/usr/bin/env bash
set -euo pipefail

# Called by .github/workflows/retry-runner-shortage.yml with the failed run's
# details in REPO, RUN_ID, RUN_ATTEMPT, WORKFLOW_ID, HEAD_BRANCH, HEAD_REPO and
# EVENT. Tested by retry-runner-shortage.test.sh.

# Retry once: a run that was already re-run is left as it is.
if [ "$RUN_ATTEMPT" != "1" ]; then
  echo "Attempt $RUN_ATTEMPT is a re-run, so it is not retried again."
  exit 0
fi

# Jobs that failed or were cancelled in this attempt.
# Read into a variable first so a failed request stops the step.
jobs=$(gh api "repos/$REPO/actions/runs/$RUN_ID/attempts/1/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion == "failure" or .conclusion == "cancelled") | "\(.id)|\(.runner_name // "")|\(.name)"')
mapfile -t bad <<< "$jobs"
if [ -z "$jobs" ]; then
  echo "No failed jobs found."
  exit 0
fi

not_acquired=()
for row in "${bad[@]}"; do
  IFS='|' read -r job_id runner job_name <<< "$row"
  notice=$(gh api "repos/$REPO/check-runs/$job_id/annotations" \
    --jq '[.[] | select((.message // "") | contains("was not acquired by Runner"))] | length')
  if [ -z "$runner" ] && [ "$notice" -gt 0 ]; then
    echo "$job_name never got a runner."
    not_acquired+=("$job_id")
  else
    echo "$job_name failed for another reason, so the run is not retried."
    exit 0
  fi
done

# A newer run for the same branch replaces this one. Re-running the
# old one would put it back in the concurrency group and could
# cancel the newer run. Checked last to keep the gap before the
# re-run short.
newer=$(gh api -X GET "repos/$REPO/actions/workflows/$WORKFLOW_ID/runs" \
  -f branch="$HEAD_BRANCH" -f event="$EVENT" -F per_page=20 \
  --jq "[.workflow_runs[] | select(.id > $RUN_ID and .head_repository.full_name == \"$HEAD_REPO\")] | length")
if [ "$newer" -gt 0 ]; then
  echo "A newer run exists for $HEAD_BRANCH, so this one is not retried."
  exit 0
fi

# Re-running one job also re-runs the jobs that need it. Only one
# job per attempt can be re-run on its own, so several go through a
# full re-run; nothing in this run failed for a real reason.
if [ "${#not_acquired[@]}" -eq 1 ]; then
  echo "Re-running the job that never got a runner."
  gh api -X POST "repos/$REPO/actions/jobs/${not_acquired[0]}/rerun" --silent
else
  echo "Re-running the run: ${#not_acquired[@]} jobs never got a runner."
  gh api -X POST "repos/$REPO/actions/runs/$RUN_ID/rerun" --silent
fi
