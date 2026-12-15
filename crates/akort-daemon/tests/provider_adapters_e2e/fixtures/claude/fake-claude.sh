#!/bin/sh
# Fake `claude -p` for provider_adapters_e2e: records argv, checks akort's launch flags and speaks stream-json.
set -u
log=${FAKE_CLAUDE_LOG:?}
store=${CLAUDE_CONFIG_DIR:?}/fake-sessions

{
  echo "--- argv"
  for arg in "$@"; do echo "$arg"; done
  echo "--- end"
} >>"$log"
echo "config_dir $CLAUDE_CONFIG_DIR" >>"$log"

fail() {
  echo "fake-claude: $*" >&2
  echo "fail $*" >>"$log"
  exit 2
}

print=0 verbose=0 strict=0 infmt= outfmt= mcp= session= resume=
while [ $# -gt 0 ]; do
  case "$1" in
  -p) print=1 ;;
  --verbose) verbose=1 ;;
  --strict-mcp-config) strict=1 ;;
  --input-format) shift; infmt=$1 ;;
  --output-format) shift; outfmt=$1 ;;
  --mcp-config) shift; mcp=$1 ;;
  --session-id) shift; session=$1 ;;
  --resume) shift; resume=$1 ;;
  --model) shift ;;
  esac
  shift
done

[ "$print" = 1 ] || fail "missing -p"
[ "$verbose" = 1 ] || fail "missing --verbose"
[ "$strict" = 1 ] || fail "missing --strict-mcp-config"
[ "$infmt" = stream-json ] || fail "input format $infmt"
[ "$outfmt" = stream-json ] || fail "output format $outfmt"
case "$mcp" in
*'"mcpServers":{"akort":'*'mcp.sock'*) ;;
*) fail "mcp-config lacks the akort server: $mcp" ;;
esac
[ -S "${AKORT_MCP_SOCK:?}" ] || fail "AKORT_MCP_SOCK is not a socket inside the session"

mkdir -p "$store"
if [ -n "$resume" ]; then
  [ -z "$session" ] || fail "--resume with --session-id"
  [ -f "$store/$resume" ] || fail "no stored session $resume"
  session=$resume
else
  [ -n "$session" ] || fail "neither --session-id nor --resume"
  [ ! -e "$store/$session" ] || fail "session $session already exists"
  : >"$store/$session"
fi
echo "pid $$ session $session" >>"$log"

usage='"usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":7}'

result() {
  printf '{"type":"result","subtype":"%s","is_error":%s,"duration_ms":1200,"session_id":"%s","result":"%s",%s}\n' "$1" "$2" "$session" "$3" "$usage"
}

# A tool-loop turn: two main-loop requests near 100k and a 180k subagent request; the result sums them past the cap.
multi() {
  printf '{"type":"assistant","parent_tool_use_id":null,"session_id":"%s","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_m1","name":"Task","input":{}}],"usage":{"input_tokens":90000,"cache_read_input_tokens":10000,"output_tokens":20}}}\n' "$session"
  printf '{"type":"assistant","parent_tool_use_id":"toolu_m1","session_id":"%s","message":{"role":"assistant","content":[{"type":"text","text":"sub"}],"usage":{"input_tokens":180000,"output_tokens":5}}}\n' "$session"
  printf '{"type":"assistant","parent_tool_use_id":null,"session_id":"%s","message":{"role":"assistant","content":[{"type":"text","text":"multi done"}],"usage":{"input_tokens":1000,"cache_creation_input_tokens":2000,"cache_read_input_tokens":105000,"output_tokens":30}}}\n' "$session"
  printf '{"type":"result","subtype":"success","is_error":false,"duration_ms":1200,"session_id":"%s","result":"done","usage":{"input_tokens":91000,"cache_creation_input_tokens":2000,"cache_read_input_tokens":115000,"output_tokens":50}}\n' "$session"
}

slow=0
while IFS= read -r line; do
  case "$line" in
  *'"subtype":"interrupt"'*)
    printf '{"type":"control_response","response":{"subtype":"success"}}\n'
    if [ "$slow" = 1 ]; then
      slow=0
      result error_during_execution true interrupted
    fi
    continue
    ;;
  *'"type":"user"'*) ;;
  *) continue ;;
  esac
  printf '%s\n' "$line" >>"$store/$session"
  n=$(wc -l <"$store/$session" | tr -d ' ')
  text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
  printf '{"type":"system","subtype":"init","session_id":"%s","tools":[],"mcp_servers":[{"name":"akort","status":"connected"}]}\n' "$session"
  if [ "$text" = MULTI ]; then
    multi
    continue
  fi
  printf '{"type":"assistant","session_id":"%s","message":{"role":"assistant","content":[{"type":"text","text":"echo[%s]: %s"}],%s}}\n' "$session" "$n" "$text" "$usage"
  printf '{"type":"assistant","session_id":"%s","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_%s","name":"mcp__akort__status","input":{"turn":%s}}],%s}}\n' "$session" "$n" "$n" "$usage"
  case "$text" in
  SLOW*) slow=1 ;;
  FAIL*) result error_during_execution true boom ;;
  *) result success false done ;;
  esac
done
echo "eof $session" >>"$log"
exit 0
