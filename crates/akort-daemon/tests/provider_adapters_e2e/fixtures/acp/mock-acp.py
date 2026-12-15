#!/usr/bin/env python3
# Mock ACP agent for provider_adapters_e2e: logs every message it reads and plays scripted turns.
import json
import os
import sys
import threading
import time

LOG = os.environ["MOCK_ACP_LOG"]
STORE = os.environ["MOCK_ACP_STORE"]
LOAD_SESSION = "--load-session" in sys.argv
MULTIPLEX = "--multiplex" in sys.argv

write_lock = threading.Lock()
log_lock = threading.Lock()
pending = {}
cancels = {}
next_request = [0]
sessions = []


def log(entry):
    entry["pid"] = os.getpid()
    with log_lock, open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def send(message):
    with write_lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def update(session_id, body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session_id, "update": body}})


def chunk(session_id, text):
    update(session_id, {"sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text}})


def ask(method, params):
    next_request[0] += 1
    rid = f"agent-{next_request[0]}"
    done = threading.Event()
    pending[rid] = [done, None]
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    done.wait(30)
    return pending.pop(rid)[1]


def prompt(rid, params):
    sid = params["sessionId"]
    last = params["prompt"][-1].get("text", "")
    if "PERMISSION" in last:
        answer = ask("session/request_permission", {
            "sessionId": sid,
            "toolCall": {"toolCallId": "perm-1", "title": "rm -rf /"},
            "options": [
                {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                {"optionId": "no", "name": "Reject", "kind": "reject_once"},
            ],
        })
        log({"permission_answer": answer})
        chunk(sid, "permission:" + json.dumps(answer, sort_keys=True))
    elif last.startswith("FAIL "):
        send({"jsonrpc": "2.0", "id": rid, "error": json.loads(last[5:])})
        return
    elif last.startswith("FAILEOF "):
        send({"jsonrpc": "2.0", "id": rid, "error": json.loads(last[8:])})
        os._exit(0)
    elif "DIEONCANCEL" in last:
        event = threading.Event()
        cancels[sid] = event
        chunk(sid, "dying")
        event.wait(30)
        os._exit(0)
    elif "STUBBORN" in last:
        chunk(sid, "stubborn")
        threading.Event().wait(30)
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
        return
    elif "SLOW" in last:
        event = threading.Event()
        cancels[sid] = event
        chunk(sid, "working")
        cancelled = event.wait(30)
        cancels.pop(sid, None)
        send({"jsonrpc": "2.0", "id": rid,
              "result": {"stopReason": "cancelled" if cancelled else "end_turn"}})
        return
    else:
        update(sid, {"sessionUpdate": "tool_call", "toolCallId": "call-1",
                     "title": "read_file", "rawInput": {"path": "a.rs"}})
        chunk(sid, f"echo[{sid}]:{last}")
    send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})


def answer_deaf(rid):
    while not os.path.exists(os.path.join(STORE, "answer")):
        time.sleep(0.02)
    send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})


def handle(message):
    log({"recv": message})
    method = message.get("method")
    rid = message.get("id")
    params = message.get("params") or {}
    if method is None:
        entry = pending.get(rid)
        if entry is not None:
            entry[1] = message.get("result", message.get("error"))
            entry[0].set()
        return
    if method == "initialize":
        caps = {"loadSession": LOAD_SESSION}
        if MULTIPLEX:
            caps["_meta"] = {"multiplexSessions": True}
        send({"jsonrpc": "2.0", "id": rid,
              "result": {"protocolVersion": 1, "agentCapabilities": caps}})
    elif method == "session/new":
        if sessions and not MULTIPLEX:
            send({"jsonrpc": "2.0", "id": rid,
                  "error": {"code": -32000, "message": "single-session agent"}})
            return
        sid = f"sess-{os.getpid()}-{len(sessions) + 1}"
        sessions.append(sid)
        open(os.path.join(STORE, sid), "w").close()
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
    elif method == "session/load":
        sid = params["sessionId"]
        if not LOAD_SESSION or not os.path.exists(os.path.join(STORE, sid)):
            send({"jsonrpc": "2.0", "id": rid,
                  "error": {"code": -32002, "message": "unknown session"}})
            return
        sessions.append(sid)
        chunk(sid, "history replayed during load")
        send({"jsonrpc": "2.0", "id": rid, "result": None})
    elif method == "session/prompt":
        if "DEAF" in params["prompt"][-1].get("text", ""):
            # Stops reading stdin until `store/resume` exists; answers once `store/answer` does.
            sid = params["sessionId"]
            chunk(sid, "deaf")
            threading.Thread(target=answer_deaf, args=(rid,), daemon=True).start()
            while not os.path.exists(os.path.join(STORE, "resume")):
                time.sleep(0.02)
            return
        if "WEDGE" in params["prompt"][-1].get("text", ""):
            # Answers, then stops reading stdin, so later writes pile up in the pipe.
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
            time.sleep(60)
            return
        threading.Thread(target=prompt, args=(rid, params), daemon=True).start()
    elif method == "session/cancel":
        # A cancel with no SLOW prompt in flight is a no-op, as the ACP spec requires.
        event = cancels.get(params["sessionId"])
        if event is not None:
            event.set()
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid,
              "error": {"code": -32601, "message": method}})


for line in sys.stdin:
    line = line.strip()
    if line:
        handle(json.loads(line))
