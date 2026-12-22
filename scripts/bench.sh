#!/usr/bin/env sh
# average hook time over 100 calls, run from a project that has `init` done
bin=${1:-ai-agentdash}
event='{"hook_event_name":"PostToolUse","session_id":"bench","tool_name":"Bash","tool_input":{"command":"ls"}}'
start=$(date +%s%N)
for _ in $(seq 100); do echo "$event" | "$bin" record; done
echo "$(( ($(date +%s%N) - start) / 100000000 )) ms per call"
rm -f .agentdash/bench.jsonl
