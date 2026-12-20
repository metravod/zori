#!/usr/bin/env python3
"""Fake ACP agent for integration testing `zori::runner::acp`.

Replays captured JSON-RPC 2.0 frames from `evidence.jsonl` across several
test modes so tests can exercise the real wire shapes without a live agent.
"""

import argparse
import json
import os
import signal
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
EVIDENCE_PATH = os.path.join(HERE, "evidence.jsonl")


def load_evidence():
    by_label = {}
    with open(EVIDENCE_PATH, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            rec = json.loads(line)
            by_label[rec["label"]] = rec["msg"]
    return by_label


def send(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def reply_result(req_id, template_msg):
    send({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": template_msg["result"],
    })


def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            continue
        return json.loads(line)


def session_update(sid, update):
    send({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": sid,
            "update": update,
        },
    })


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--mode",
        required=True,
        choices=[
            "full",
            "permission_reject",
            "permission_eof",
            "cancel",
            "load",
            "load_fail",
            "set_mode_echo",
            "eof_on_prompt",
            "fs_disabled",
            "env_echo",
            "opencode",
            "opencode_reject_model",
            "opencode_reject_mode",
            "opencode_permission",
            "opencode_load_fail",
        ],
    )
    args, _ = parser.parse_known_args()
    sigterm_seen = False
    if args.mode == "cancel":
        # Like real `devin acp`, let SIGTERM be handled gracefully while replying
        # with `stopReason: "cancelled"` after `session/cancel`.
        def _on_sigterm(*_):
            nonlocal sigterm_seen
            sigterm_seen = True
        signal.signal(signal.SIGTERM, _on_sigterm)
    ev = load_evidence()
    sid = "showy-redcurrant"
    current_mode = "accept-edits"
    oc_model = "opencode/big-pickle"
    oc_mode = "build"
    oc_effort = "medium"
    oc_prompts = 0

    def is_opencode():
        return args.mode.startswith("opencode")

    def opencode_config():
        options = [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": oc_model,
                "options": [
                    {"value": "opencode/big-pickle", "name": "Big Pickle"},
                    {"value": "zai-coding-plan/glm-5.4", "name": "GLM 5.4"},
                ],
            },
            {
                "id": "mode",
                "name": "Session Mode",
                "category": "mode",
                "type": "select",
                "currentValue": oc_mode,
                "options": [
                    {"value": "build", "name": "Build"},
                    {"value": "plan", "name": "Plan"},
                ],
            },
        ]
        if oc_model == "zai-coding-plan/glm-5.4":
            options.append({
                "id": "effort",
                "name": "Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": oc_effort,
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "medium", "name": "Medium"},
                    {"value": "high", "name": "High"},
                ],
            })
        return options

    def opencode_session_new_result():
        return {"result": {"sessionId": sid, "configOptions": opencode_config()}}

    def opencode_session_load_result():
        return {"result": {"configOptions": opencode_config()}}

    while True:
        msg = read_msg()
        if msg is None:
            break

        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            # Verify client declared fs capabilities disabled.
            caps = params.get("clientCapabilities") or {}
            fs_caps = caps.get("fs") or {}
            if fs_caps.get("readTextFile") is not False or fs_caps.get("writeTextFile") is not False:
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32602,
                        "message": f"expected fs capabilities false, got {fs_caps!r}",
                    },
                })
                continue
            reply_result(req_id, ev["initialize.result"])

        elif method == "session/new":
            sid = ev["session/new.result"]["result"]["sessionId"]
            if args.mode == "full":
                # Emit service updates and an unknown future kind to verify graceful handling.
                session_update(sid, {"sessionUpdate": "config_option_update", "configOptions": []})
                session_update(sid, {"sessionUpdate": "current_mode_update", "currentModeId": "accept-edits"})
                session_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": []})
                session_update(sid, {"sessionUpdate": "session_info_update", "_meta": {"event": "ready"}})
                session_update(sid, {"sessionUpdate": "future_unknown_kind", "payload": 42})
            reply_result(
                req_id,
                opencode_session_new_result() if is_opencode() else ev["session/new.result"],
            )

        elif method == "session/load":
            if args.mode in ("load_fail", "opencode_load_fail"):
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32001,
                        "message": "session not found",
                    },
                })
                continue
            sid = params.get("sessionId", sid)
            # Replay history before sending the session/load response.
            session_update(sid, {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "Remember codeword banana-42"},
            })
            send(ev["agent_thought_chunk"])
            session_update(sid, {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "ok"},
            })
            send(ev["tool_call (Read hello.txt)"])
            send(ev["tool_call_update (completed)"])
            reply_result(
                req_id,
                opencode_session_load_result()
                if is_opencode()
                else ev["session/load.result (new process, resumed)"],
            )

        elif method == "session/set_config_option":
            config_id = params.get("configId", "")
            value = params.get("value", "")
            if args.mode == "opencode_reject_model" and config_id == "model":
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": "unknown model"},
                })
                continue
            if args.mode == "opencode_reject_mode" and config_id == "mode":
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": "mode change rejected"},
                })
                continue
            current = next(
                (opt for opt in opencode_config() if opt.get("id") == config_id),
                None,
            )
            if current is None:
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": f"unknown config option {config_id}"},
                })
                continue
            valid = [choice.get("value") for choice in current.get("options", [])]
            if valid and value not in valid:
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": f"invalid value {value} for {config_id}"},
                })
                continue
            if value == current.get("currentValue"):
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": f"redundant value {value} for {config_id}"},
                })
                continue
            if config_id == "model":
                oc_model = value
                if value != "zai-coding-plan/glm-5.4":
                    oc_effort = "medium"
            elif config_id == "effort":
                oc_effort = value
            elif config_id == "mode":
                oc_mode = value
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"configOptions": opencode_config()},
            })

        elif method == "session/set_mode":
            current_mode = params.get("modeId", current_mode)
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {},
            })

        elif method == "session/prompt":
            if args.mode == "env_echo":
                reply_text = "tmp={} cargo={} owned={}".format(
                    os.environ.get("TMPDIR", ""),
                    os.environ.get("CARGO_TARGET_DIR", ""),
                    os.environ.get("ZORI_OWNED_DIR", ""),
                )
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_text},
                })
                reply_result(req_id, ev["prompt.result end_turn usage (P1 ok)"])

            elif args.mode == "full":
                send(ev["agent_thought_chunk"])
                session_update(sid, {
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Read hello.txt", "priority": "high", "status": "in_progress"},
                        {"content": "Report contents", "priority": "medium", "status": "pending"},
                    ],
                })
                send(ev["tool_call (Read hello.txt)"])
                session_update(sid, {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "exec:0#50ee2c6db1fa4d9e907265f63d8e276f",
                    "status": "in_progress",
                })
                send(ev["tool_call_update (completed)"])
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ZORI-PROBE-"},
                })
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "CONTENT-7"},
                })
                send(ev["usage_update (context size + tokens)"])
                reply_result(req_id, ev["prompt.result end_turn usage (P2 read)"])

            elif args.mode in ("opencode", "opencode_load_fail"):
                prompt_text = ""
                for block in params.get("prompt") or []:
                    if block.get("type") == "text":
                        prompt_text += block.get("text", "")
                turn = 2 if "second turn" in prompt_text else 1
                oc_prompts += 1
                total_cost = 0.12 if turn == 1 else 0.17
                session_update(sid, {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "opencode thought"},
                })
                tool_id = "opencode-terminal-1"
                session_update(sid, {
                    "sessionUpdate": "tool_call",
                    "toolCallId": tool_id,
                    "title": "printf cumulative",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": {"command": "printf output"},
                })
                session_update(sid, {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_id,
                    "status": "in_progress",
                    "content": [
                        {
                            "type": "content",
                            "content": {"type": "text", "text": "snapshot-1\n"},
                        }
                    ],
                })
                session_update(sid, {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_id,
                    "status": "in_progress",
                    "content": [
                        {
                            "type": "content",
                            "content": {"type": "text", "text": "snapshot-1\nsnapshot-2\n"},
                        }
                    ],
                })
                # A terminal status-only update must preserve the last cumulative snapshot.
                session_update(sid, {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_id,
                    "status": "completed",
                    "_meta": {"terminal_exit": {"terminal_id": "term-1", "exit_code": 0}},
                })
                session_update(sid, {"sessionUpdate": "available_commands_update", "availableCommands": []})
                session_update(sid, {"sessionUpdate": "opencode_future_unknown", "payload": {"nested": True}})
                dash = "yes" if prompt_text.startswith("-") else "no"
                reply_text = (
                    f"OC model={oc_model} effort={oc_effort} mode={oc_mode} "
                    f"dash={dash} prompt={turn}"
                )
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_text[:32]},
                })
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_text[32:]},
                })
                session_update(sid, {
                    "sessionUpdate": "usage_update",
                    "used": 12000,
                    "size": 262144,
                    "cost": {"amount": total_cost, "currency": "USD"},
                })
                reply_result(req_id, {
                    "result": {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 10,
                            "outputTokens": 5,
                            "totalTokens": 15,
                            "thoughtTokens": 2,
                            "cachedReadTokens": 3,
                            "cachedWriteTokens": 1,
                        },
                    },
                })

            elif args.mode == "opencode_permission":
                perm_req = ev["session/request_permission (denied)"]
                expected_perm_id = perm_req["id"]
                send(perm_req)
                perm_resp = read_msg()
                if perm_resp is None:
                    break
                outcome = (perm_resp.get("result") or {}).get("outcome") or {}
                if perm_resp.get("id") == expected_perm_id and outcome.get("outcome") == "selected":
                    chosen = outcome.get("optionId", "")
                    session_update(sid, {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"opencode-permission:{chosen}"},
                    })
                else:
                    session_update(sid, {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "opencode-permission:unexpected"},
                    })
                reply_result(req_id, {
                    "result": {
                        "stopReason": "end_turn",
                        "usage": {"inputTokens": 2, "outputTokens": 1, "totalTokens": 3},
                    },
                })

            elif args.mode == "permission_reject":
                perm_req = ev["session/request_permission (denied)"]
                expected_perm_id = perm_req["id"]
                send(perm_req)
                # Wait for the client's response to session/request_permission.
                perm_resp = read_msg()
                if perm_resp is None:
                    break
                outcome = (perm_resp.get("result") or {}).get("outcome") or {}
                if perm_resp.get("id") == expected_perm_id and outcome.get("outcome") == "selected":
                    chosen = outcome.get("optionId", "")
                    session_update(sid, {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"permission:{chosen}"},
                    })
                else:
                    session_update(sid, {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"permission:{outcome.get('outcome', 'unexpected')}"},
                    })
                reply_result(req_id, ev["prompt.result end_turn usage (P3 write-deny)"])

            elif args.mode == "permission_eof":
                send(ev["session/request_permission (denied)"])
                time.sleep(0.1)
                sys.exit(1)

            elif args.mode == "set_mode_echo":
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"mode:{current_mode}"},
                })
                reply_result(req_id, ev["prompt.result end_turn usage (P1 ok)"])

            elif args.mode == "load_fail":
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "recovered-new-session"},
                })
                reply_result(req_id, ev["prompt.result end_turn usage (P1 ok)"])

            elif args.mode == "cancel":
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "working..."},
                })
                # Wait until client sends session/cancel.
                while True:
                    next_msg = read_msg()
                    if next_msg is None:
                        return
                    if next_msg.get("method") == "session/cancel":
                        tag = "sigterm_first" if sigterm_seen else "cancel_before_sigterm"
                        session_update(sid, {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": f" [{tag}]"},
                        })
                        reply_result(req_id, ev["prompt.result cancelled (session/cancel)"])
                        break

            elif args.mode == "load":
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "banana-42"},
                })
                reply_result(req_id, ev["prompt.result end_turn usage (P1 ok)"])

            elif args.mode == "eof_on_prompt":
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "partial before crash"},
                })
                sys.exit(0)

            elif args.mode == "fs_disabled":
                send({
                    "jsonrpc": "2.0",
                    "id": "fs-req-1",
                    "method": "fs/read_text_file",
                    "params": {"path": "hello.txt"},
                })
                resp = read_msg()
                if resp is None:
                    break
                err_code = (resp.get("error") or {}).get("code")
                session_update(sid, {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"fs_error_code:{err_code}"},
                })
                reply_result(req_id, ev["prompt.result end_turn usage (P1 ok)"])


if __name__ == "__main__":
    main()
