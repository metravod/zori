#!/usr/bin/env bash
# Deterministic Crew harness used by web/crew.e2e.mjs. It is deliberately a
# real child process: it reads the rendered Crew prompt, publishes real
# artifacts and routes real ask/handoff/reply messages through the zori CLI.
set -euo pipefail

PROMPT=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -p|--prompt)
      PROMPT="${2:-}"
      shift 2
      ;;
    --model|--permission-mode|--mode)
      shift 2 2>/dev/null || shift
      ;;
    *)
      shift
      ;;
  esac
done
if [ -z "$PROMPT" ] && [ ! -t 0 ]; then
  PROMPT=$(cat)
fi

member="${ZORI_NODE_ID:-unknown}"
run_id="${ZORI_RUN_ID:-unknown}"
invocation="${ZORI_INVOCATION_ID:-unknown}"
zori_bin="${ZORI_BIN:-zori}"
state="${FAKE_CREW_STATE:-${TMPDIR:-/tmp}/zori-fake-crew-state}"
mkdir -p "$state"
log="$state/harness.log"

count_file="$state/$member.count"
count=0
if [ -f "$count_file" ]; then
  count=$(cat "$count_file" 2>/dev/null || printf '0')
fi
count=$((count + 1))
printf '%s\n' "$count" > "$count_file"
printf '%s\n' "$PROMPT" > "$state/prompt-$member-$invocation-$count.txt"
{
  printf '\n=== %s %s %s attempt=%s cwd=%s ===\n' "$(date +%s 2>/dev/null || printf 0)" "$run_id" "$member" "$invocation" "$PWD"
  printf '%s\n' "$PROMPT" | head -80
} >> "$log"

crew_call() {
  printf '+ %s crew %s\n' "$zori_bin" "$*" >> "$log"
  if ! "$zori_bin" crew "$@" >> "$log" 2>&1; then
    printf 'crew command failed: %s\n' "$*" >> "$log"
    return 70
  fi
}

crew_json() {
  local out rc
  printf '+ %s crew %s --json\n' "$zori_bin" "$*" >> "$log"
  set +e
  out=$("$zori_bin" crew "$@" --json 2>>"$log")
  rc=$?
  set -e
  printf '%s\n' "$out" >> "$log"
  if [ "$rc" -ne 0 ]; then
    printf 'crew command failed (%s): %s\n' "$rc" "$*" >> "$log"
    return 70
  fi
  printf '%s' "$out"
}

json_field() {
  python3 -c 'import sys,json; print(json.load(sys.stdin)[sys.argv[1]][sys.argv[2]])' "$1" "$2"
}

has() {
  [[ "$PROMPT" == *"$1"* ]]
}

publish_document() {
  local file="$1" description="$2" published aid
  published=$(crew_json publish "$file" --kind document --description "$description")
  aid=$(printf '%s' "$published" | json_field artifact id)
  printf '%s' "$aid"
}

write_shared() {
  mkdir -p crewwork
  printf '%s\n' "$1" >> shared.log
}

if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
  printf 'resolved-by-%s\n' "$member" > conflict.txt
  git add conflict.txt
  echo "INTEGRATION-FIXED-BY-$member"
  exit 0
fi

if has 'PARALLEL-CONFLICT'; then
  barrier="$state/parallel-conflict-started"
  printf '%s\n' "$member" >> "$barrier"
  for _ in $(seq 1 500); do
    if [ "$(sort -u "$barrier" 2>/dev/null | wc -l)" -ge 2 ]; then
      break
    fi
    sleep 0.02
  done
  printf '%s\n' "$member" > conflict.txt
  echo "PARALLEL-CONFLICT-WRITE-$member"
  exit 0
fi

if has 'LONG-STOP'; then
  echo "LONG-RUNNING-READY $member"
  sleep 120
  echo "LONG-RUNNING-UNEXPECTED-END"
  exit 0
fi

if has 'NEED-OPERATOR'; then
  marker="$state/operator-$invocation"
  if [ ! -f "$marker" ]; then
    touch "$marker"
    echo "ASK: Should I use the safe fixture path?"
    exit 0
  fi
  if has 'operator-approved-42'; then
    echo "OPERATOR-ANSWER-CONTINUED: operator-approved-42"
  else
    echo "OPERATOR-ANSWER-MISSING"
  fi
  exit 0
fi

case "$member" in
  architect)
    if has 'Crew replies to your consultation' || has '## Reply from @dev'; then
      write_shared "ARCHITECT-FINAL-EDIT"
      if has 'DEV-REPLY'; then
        echo "ARCHITECT-FINAL: received DEV-REPLY with artifact evidence"
      else
        echo "ARCHITECT-FINAL-MISSING-DEV-REPLY"
      fi
    elif has 'CONTINUE-CONTEXT'; then
      if has 'Recent own history' || has 'ARCHITECT-FINAL'; then
        echo "CONTEXT-CONTINUED: prior final visible in rolling context"
      else
        echo "CONTEXT-MISSING-PRIOR-FINAL"
      fi
    elif has 'AFTER-RESTART'; then
      if has 'Recent own history' || has 'ARCHITECT-FINAL'; then
        echo "RESTART-CONTINUED: saved team history visible"
      else
        echo "RESTART-HISTORY-MISSING"
      fi
    elif has 'PHONE-CHECK'; then
      echo "PHONE-CONTINUED: mobile interaction visible"
    elif has 'HANDOFF-QA'; then
      mkdir -p crewwork
      printf 'QA-HANDOFF-BRIEF: validate the handoff path\n' > crewwork/qa-brief.md
      write_shared "ARCHITECT-HANDOFF-EDIT"
      qa_art=$(publish_document crewwork/qa-brief.md "Architect QA handoff brief")
      crew_call say --to qa --handoff --artifact "$qa_art" "QA-VALIDATE the handoff with artifact $qa_art" --json
      echo "ARCHITECT-HANDED-OFF-QA $qa_art"
    else
      mkdir -p crewwork
      printf 'PLAN-ALPHA: deterministic integration plan\nartifacts and diff must travel to dev\n' > crewwork/architect-plan.md
      write_shared "ARCHITECT-WORK-EDIT"
      plan_art=$(publish_document crewwork/architect-plan.md "Architect plan artifact")
      crew_call say --to dev --ask --artifact "$plan_art" "Please review PLAN-ALPHA and the workspace diff; reply with artifact evidence." --json
      echo "ARCHITECT-ASKED-DEV $plan_art"
    fi
    ;;
  dev)
    if has 'Please review PLAN-ALPHA'; then
      ids=$(printf '%s' "$PROMPT" | grep -o 'art-[0-9][0-9]*' | awk '!seen[$0]++' || true)
      first_id=$(printf '%s\n' "$ids" | sed '/^$/d' | head -n 1)
      first_body=""
      diff_seen="no"
      output_seen="no"
      art_count=0
      for aid in $ids; do
        art_count=$((art_count + 1))
        body=""
        if body=$("$zori_bin" crew artifact "$aid" 2>>"$log"); then
          printf '%s\n' "$body" > "$state/dev-received-$aid.txt"
          case "$body" in
            *ARCHITECT-WORK-EDIT*) diff_seen="yes" ;;
          esac
          case "$body" in
            *ARCHITECT-ASKED-DEV*) output_seen="yes" ;;
          esac
          if [ -z "$first_body" ]; then
            first_body=$(printf '%s\n' "$body" | head -n 1)
          fi
        fi
      done
      mkdir -p crewwork
      printf 'DEV-REVIEW: first=%s (%s); artifacts=%s diff=%s output=%s\n' "$first_id" "$first_body" "$art_count" "$diff_seen" "$output_seen" > crewwork/dev-review.md
      write_shared "DEV-WORK-EDIT"
      review_art=$(publish_document crewwork/dev-review.md "Dev review artifact")
      crew_call say --reply --artifact "$review_art" "DEV-REPLY: reviewed $first_id; artifacts=$art_count diff=$diff_seen output=$output_seen" --json
      echo "DEV-FINISHED $review_art"
    else
      echo "DEV-GENERIC-READY"
    fi
    ;;
  qa)
    if has 'QA-VALIDATE'; then
      ids=$(printf '%s' "$PROMPT" | grep -o 'art-[0-9][0-9]*' | awk '!seen[$0]++' || true)
      art_count=0
      for aid in $ids; do art_count=$((art_count + 1)); done
      mkdir -p crewwork
      printf 'QA-VALIDATION: handoff artifacts=%s\n' "$art_count" > crewwork/qa-validation.md
      write_shared "QA-WORK-EDIT"
      echo "QA-VALIDATION: handoff artifacts=$art_count"
    else
      echo "QA-GENERIC-READY"
    fi
    ;;
  *)
    echo "GENERIC-$member-READY"
    ;;
esac
