#!/usr/bin/env python3
"""Deterministic fake `ego-browser` fixture for t3-server Gemini Web HTTP E2E tests."""

import json
import mimetypes
import os
import re
import sys

STATE_FILE = os.environ["GEMINI_WEB_FIXTURE_STATE"]
MARKER = "__T3_GEMINI_WEB__:"


def load_state():
    with open(STATE_FILE, "r", encoding="utf-8") as f:
        return json.load(f)


def save_state(state):
    # Tests poll this file while the fixture runs; replace it atomically so a
    # reader never sees a half-written document.
    tmp = STATE_FILE + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(state, f)
    os.replace(tmp, STATE_FILE)


def emit_marker(state, payload):
    line = MARKER + json.dumps(payload) + "\n"
    if state.get("emit_to_stderr"):
        sys.stderr.write(line)
        sys.stderr.flush()
    else:
        sys.stdout.write(line)
        sys.stdout.flush()


def parse_input(script):
    m = re.search(r"const INPUT = (\{.*?\});", script, re.S)
    if not m:
        raise RuntimeError("missing INPUT json in script")
    return json.loads(m.group(1))


def urls_compatible(expected, actual):
    if not expected:
        return True
    e = expected.split("?")[0].split("#")[0].rstrip("/")
    a = actual.split("?")[0].split("#")[0].rstrip("/")
    if e == a:
        return True
    if e.endswith("/app") and "/app/" in a:
        return True
    return False


def main():
    if sys.argv[1:2] != ["nodejs"]:
        sys.stderr.write(f"unexpected args: {sys.argv[1:]}\n")
        sys.exit(2)

    script = sys.stdin.read()
    inp = parse_input(script)
    state = load_state()
    state.setdefault("calls", [])

    # 1. open_and_probe
    if "target_url" in inp:
        state["calls"].append({"op": "open", "target_url": inp["target_url"]})
        if state.get("fail_open_error"):
            save_state(state)
            sys.stderr.write(state["fail_open_error"] + "\n")
            sys.exit(1)

        if state.get("open_override_url"):
            state["current_url"] = state["open_override_url"]
        else:
            # Opening navigates to the exact target; `/app` is always a new chat.
            state["current_url"] = inp["target_url"]

        save_state(state)
        out = {
            "task_space_id": state.get("task_space_id", 42),
            "page_label": state.get("page_label", "p1"),
            "url": state["current_url"],
            "login_detected": bool(state.get("login_detected", False)),
            "usage_limit_text": state.get("usage_limit_text"),
            "responding": bool(state.get("responding", False)),
            "has_editor": bool(state.get("has_editor", True)),
            "user_turns": state.get("user_turns", 0),
            "last_user_text": state.get("last_user_text", ""),
            "model_turns": state.get("model_turns", 0),
            "latest_model_text": state.get("latest_model_text", ""),
            "current_mode": state.get("current_mode", "自動モード"),
            "dom_issue": state.get("dom_issue"),
        }
        emit_marker(state, out)
        return

    # 2. stop_generation
    if "expected_conversation_url" in inp:
        exp = inp.get("expected_conversation_url")
        cur = state.get("current_url", "")
        state["calls"].append({"op": "stop", "expected_url": exp, "current_url": cur})
        if exp and not urls_compatible(exp, cur):
            save_state(state)
            emit_marker(state, {"stopped": False, "reason": "conversation_mismatch", "url": cur})
            return
        if not state.get("responding", False):
            save_state(state)
            emit_marker(state, {"stopped": False, "reason": "not_responding", "url": cur})
            return
        state["responding"] = False
        state["stopped_clicked"] = True
        save_state(state)
        emit_marker(state, {"stopped": True, "reason": None, "url": cur})
        return

    # 3. select_model_and_submit
    if "prompt" in inp:
        prompt = inp["prompt"]
        images = []
        image_paths = inp.get("image_paths", [])
        image_mime_types = inp.get("image_mime_types", [])
        image_sizes = inp.get("image_sizes", [])
        if len(image_paths) != len(image_mime_types) or len(image_paths) != len(image_sizes):
            raise RuntimeError("staged image metadata is incomplete")
        for index, path in enumerate(image_paths):
            with open(path, "rb") as image_file:
                image_bytes = image_file.read()
            image = {
                "name": os.path.basename(path),
                "mime_type": mimetypes.guess_type(path)[0],
                "size_bytes": len(image_bytes),
            }
            if (
                image["mime_type"] != inp["image_mime_types"][index]
                or image["size_bytes"] != inp["image_sizes"][index]
            ):
                raise RuntimeError("staged image metadata does not match attachment")
            images.append(image)
        state["calls"].append({
            "op": "submit",
            "model": inp["model"],
            "effort": inp.get("effort"),
            "prompt": prompt,
            "images": images,
        })
        state["submit_count"] = state.get("submit_count", 0) + 1

        if state.get("submit_error_after_deliver"):
            # Prompt actually landed in DOM, but RPC failed/timed out after clicking send!
            state["submit_error_after_deliver"] = False
            state["user_turns"] = state.get("user_turns", 0) + 1
            state["last_user_text"] = prompt
            state["current_url"] = state.get("next_conversation_url", "https://gemini.google.com/app/conv_reconciled")
            state["responding"] = True
            state["poll_countdown"] = 1
            state["queued_answer"] = state.get("reconciled_answer", "Reconciled answer without duplicate send")
            save_state(state)
            sys.stderr.write("Error: timeout waiting after send\n")
            sys.exit(1)

        if state.get("fail_submit_error"):
            save_state(state)
            sys.stderr.write(state["fail_submit_error"] + "\n")
            sys.exit(1)

        state["user_turns"] = state.get("user_turns", 0) + 1
        state["last_user_text"] = prompt
        if state.get("current_url", "https://gemini.google.com/app") == "https://gemini.google.com/app":
            state["current_url"] = state.get("next_conversation_url", "https://gemini.google.com/app/conv_abc123")

        if state.get("hold_responding"):
            state["responding"] = True
        else:
            # Tool-loop scenario: decide answer based on whether prompt contains tool results
            if "T3 ローカルツール実行結果:" in prompt and state.get("answer_after_tool"):
                state["queued_answer"] = state["answer_after_tool"]
            elif state.get("turn_answers"):
                idx = state["submit_count"] - 1
                answers = state["turn_answers"]
                state["queued_answer"] = answers[min(idx, len(answers) - 1)]
            else:
                state["queued_answer"] = f"Web reply ({inp['model']}): {prompt}"
            state["responding"] = True
            state["poll_countdown"] = 1

        save_state(state)
        emit_marker(state, {
            "url": state["current_url"],
            "submitted": True,
            "user_turns": state["user_turns"],
            "model_turns": state.get("model_turns", 0),
            "responding": state["responding"],
            "latest_model_text": state.get("latest_model_text", ""),
            "dom_issue": None,
        })
        return

    # 4. poll_response / reconcile_submission
    state["calls"].append({"op": "poll", "url": state.get("current_url", "")})
    if state.get("switch_url_on_next_poll"):
        state["current_url"] = state.pop("switch_url_on_next_poll")

    if state.get("responding") and not state.get("hold_responding"):
        cd = state.get("poll_countdown", 0)
        if cd > 0:
            state["poll_countdown"] = cd - 1
            if not state.get("model_turns_incremented_for_stream"):
                state["model_turns"] = state.get("model_turns", 0) + 1
                state["model_turns_incremented_for_stream"] = True
            full = state.get("queued_answer", "")
            half = max(1, len(full) // 2)
            state["latest_model_text"] = full[:half]
        else:
            if not state.get("model_turns_incremented_for_stream"):
                state["model_turns"] = state.get("model_turns", 0) + 1
            state["model_turns_incremented_for_stream"] = False
            state["latest_model_text"] = state.get("queued_answer", "")
            state["responding"] = False
            if state.get("switch_url_after_tool_answer"):
                # Prepare URL switch for the pre-delivery poll check
                state["switch_url_on_next_poll"] = state.pop("switch_url_after_tool_answer")

    save_state(state)
    emit_marker(state, {
        "task_space_id": state.get("task_space_id", 42),
        "page_label": state.get("page_label", "p1"),
        "url": state.get("current_url", ""),
        "login_detected": bool(state.get("login_detected", False)),
        "usage_limit_text": state.get("usage_limit_text"),
        "responding": bool(state.get("responding", False)),
        "has_editor": bool(state.get("has_editor", True)),
        "user_turns": state.get("user_turns", 0),
        "last_user_text": state.get("last_user_text", ""),
        "model_turns": state.get("model_turns", 0),
        "latest_model_text": state.get("latest_model_text", ""),
        "current_mode": state.get("current_mode", "自動モード"),
        "dom_issue": state.get("dom_issue"),
    })


if __name__ == "__main__":
    main()
