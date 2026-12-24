#!/usr/bin/env python3
"""Small stateful SwiftCUA stand-in. It never accesses a desktop or network."""
import json
from pathlib import Path
import sys

method, args = sys.argv[2], json.loads(sys.argv[3])
path = Path(__file__).with_suffix(".json")
s = json.loads(path.read_text()) if path.exists() else {
    "sidebar": False, "chat": 0, "draft": "", "sent": "", "menu": False,
    "retried": False, "busy": 0, "model": "hydrogen", "submitted": [],
    "conversations": [[]]
}

def button(i, identifier, label="", selected=False):
    return dict(index=i, role="AXButton", identifier=identifier, description=label,
                states=["enabled", "selected"] if selected else ["enabled"])

if method == "getAppState":
    scoped_reads = 0
    resume_truncated = False
    if "windowId" in args and s.get("scenario") in (
        "scoped_truncated_once", "scoped_truncated_always", "scoped_truncated_window_changed"
    ):
        scoped_reads = s["scoped_reads"] = s.get("scoped_reads", 0) + 1
        path.write_text(json.dumps(s))
    if not s["busy"]:
        s["busy"] = 1
        path.write_text(json.dumps(s))
        print("[1007] AX error -25204", file=sys.stderr)
        sys.exit(1)
    controls = [button(1, "tab_stop_model_selector", s["model"]), button(2, "sidebar_toggle"),
                dict(index=3, role="AXTextArea", value=s["draft"]),
                button(4, "send_button")]
    if s.get("scenario") == "task_parallel":
        controls.append(button(30, "chat-input-mode-ask", "Chat", not s.get("task_mode", False)))
        controls.append(button(31, "chat-input-mode-assign", "Task", s.get("task_mode", False)))
        if s.get("task_mode", False):
            if s.get("selected_folder"):
                controls.append(button(32, None, "削除"))
                controls.append(button(33, None, Path(s["selected_folder"]).name))
            else:
                controls.append(button(33, None, "フォルダ"))
        if s.get("folder_menu"):
            items = []
            for fi, folder in enumerate(s.get("recent_folders", [])):
                items.append(dict(index=200 + fi, role="AXMenuItem", title=Path(folder).name, value=folder, states=["enabled"]))
            items.append(dict(index=299, role="AXMenuItem", identifier="performAction", title="新しいフォルダを追加…", states=["enabled"]))
            controls.append(dict(role="AXMenu", children=items))
        if s.get("pending_sheet"):
            controls.append(dict(role="AXSheet", children=[button(40, "action-button-1", "許可")]))
        if s.get("mention_popover"):
            controls.append(dict(role="AXPopover", identifier="borderlessPopoverWindow", children=[
                button(50, None, "GitHub MCP Server, GitHub MCP Server に接続して操作する, コネクタ")
            ]))
    if s.get("scenario") not in ("sidebar_new_chat", "truncated_long_chat"):
        controls.append(button(6, "newChat_button" if s["sent"] else "tempChat_button"))
    if s["menu"]:
        controls.append(dict(role="AXPopover", children=[
            button(5, None, s["model"], True), button(10, None, "思考レベル"),
            button(11, None, "高、高速")]))
    if s["sidebar"]:
        controls.append(button(7, "sidebar_header_search"))
        if s.get("scenario") in ("sidebar_new_chat", "truncated_long_chat"):
            controls.append(button(6, None, "新しいチャット"))
        resume_case = s.get("resume_case")
        if resume_case == "truncated":
            s["resume_reads"] = s.get("resume_reads", 0) + 1
            resume_truncated = s["resume_reads"] <= 2
        # Like the app: an unsent chat is not listed, and just after the first
        # message the previous conversation stays highlighted for a moment.
        highlighted = s["chat"]
        if s.get("stale_reads", 0) > 0:
            s["stale_reads"] -= 1
            highlighted = s.get("previous_chat")
        for chat in range(len(s["conversations"])):
            if not s["conversations"][chat]:
                continue
            label = f"task-{chat}"
            identifier = f"sidebar.conversation.{chat}"
            if resume_case:
                if chat == 1 and (resume_case == "missing" or resume_truncated):
                    continue
                identifier = "sidebar.conversation.fixture" + ("" if chat == 1 else "-other")
                label = "Same title"
            if s.get("scenario") == "task_parallel":
                rem = s.get("conv_running_polls", {}).get(str(chat), 0)
                if rem > 0:
                    s["conv_running_polls"][str(chat)] = rem - 1
                    label = f"{label}、処理中"
            controls.append(button(100 + chat, identifier, label, selected=chat == highlighted))
    history = s["conversations"][s["chat"]]
    for turn, prompt in enumerate(history):
        controls.append(dict(role="AXHeading", description=prompt))
        if s.get("scenario") == "task_parallel" and not s.get("conv_approved", {}).get(str(s["chat"]), False):
            controls.append(button(41, None, "実行を許可"))
            children = []
        elif s.get("resume_case") == "offline" and turn == len(history) - 1:
            children = [dict(role="AXStaticText", value="現在、Gemini は回答できません。しばらくしてからもう一度お試しください。")]
        elif turn < len(history) - 1 or s["retried"]:
            children = [dict(role="AXStaticText", value="回答" * 4000 + " @all")]
        else:
            children = [dict(role="AXStaticText", value="エラーが発生しました（1213）"), button(9, None, "再試行")]
        controls.append(dict(role="AXRow", children=children))
    def filtered(node, query):
        children = [item for child in node.get("children", []) if (item := filtered(child, query))]
        if children or any(query in str(node.get(k) or "") for k in ["role", "identifier", "description", "value"]):
            return dict(node, children=children)
    scoped_truncated = scoped_reads == 1 or (
        scoped_reads > 0 and s.get("scenario") == "scoped_truncated_always"
    )
    if scoped_truncated:
        controls = [node for node in controls if node.get("identifier") in (
            "sidebar_toggle", "sidebar_header_search"
        )]
    if s.get("generating_chat0") and s["chat"] == 0:
        controls.append(button(8, "stop_button"))
    long_chat_truncated = (
        s.get("scenario") == "truncated_long_chat"
        and s["chat"] == 0
        and not s["sidebar"]
    )
    if long_chat_truncated:
        controls = [node for node in controls if node.get("identifier") != "sidebar_toggle"]
    # A closing sidebar yields truncated trees: first without the sidebar and the
    # chat, then with the sidebar back, and only then the settled window.
    moving = s.get("sidebar_moving", 0)
    if moving:
        s["sidebar_moving"] = moving - 1
        controls = [button(2, "sidebar_toggle")]
        if moving == 1:
            controls.append(button(7, "sidebar_header_search"))
    q = args.get("query")
    if q:
        controls = [item for node in controls if (item := filtered(node, q))]
    window_id = 2 if scoped_reads > 1 and s.get("scenario") == "scoped_truncated_window_changed" else 1
    state = {"info":{"window":{"id":window_id}},"accessibility":{"nodes":controls}}
    if scoped_truncated or long_chat_truncated or resume_truncated or moving:
        state["accessibility"]["truncated"] = True
    print(json.dumps({"state":state}))
elif method == "setValue":
    assert args["elementIndex"] == 3
    s["draft"] = args["value"]
    if s.get("scenario") == "task_parallel" and str(args["value"]).startswith("@GitHub"):
        s["mention_popover"] = True
    print('{"accepted":true}')
elif method == "typeText":
    s["draft"] = s.get("draft", "") + args["text"]
    print('{"accepted":true}')
elif method == "pressKey":
    key = args.get("key")
    if key == "Control+Command+s":
        s["sidebar"] = not s["sidebar"]
    elif key == "Escape":
        s["menu"] = False
    elif key == "Command+n":
        s["previous_chat"] = s["chat"]
        s["chat"] = len(s["conversations"])
        s["conversations"].append([])
        s["sent"], s["retried"] = "", False
    else:
        raise AssertionError(key)
    print('{"accepted":true}')
elif method == "click":
    s["clicks"] = s.get("clicks", 0) + 1
    i = args["elementIndex"]
    # Like the app while its sidebar moves: accept the press and do nothing.
    if s.get("flaky_ui") and i in (2, 6):
        ignored = s.setdefault("ignored_presses", {"2": 1, "6": 1})
        if ignored[str(i)] > 0:
            ignored[str(i)] -= 1
            s["ignored_total"] = s.get("ignored_total", 0) + 1
            i = None
        else:
            ignored[str(i)] = 1
    if i is None: pass
    elif i == 1: s["menu"] = not s["menu"]
    elif i == 2:
        s["sidebar"] = not s["sidebar"]
        if s.get("slow_sidebar") and not s["sidebar"]:
            s["sidebar_moving"] = 2
    elif i == 4:
        if any(v > 0 for v in s.get("conv_running_polls", {}).values()):
            s["dispatch_while_running"] = True
        s["sent"], s["draft"] = s["draft"], ""
        if not s["conversations"][s["chat"]]:
            s["stale_reads"] = 3
        s["submitted"].append(s["sent"])
        s["conversations"][s["chat"]].append(s["sent"])
        s["retried"] = s.get("scenario") == "task_parallel" or bool(s.get("resume_case"))
        if s.get("scenario") == "task_parallel":
            s.setdefault("conv_running_polls", {})[str(s["chat"])] = 10
            if s.get("flaky_ui"):
                # More than one sidebar call can press: the first look after sending fails.
                s["ignored_presses"]["2"] = 4
            if s.get("selected_folder"):
                s.setdefault("conv_folders", {})[str(s["chat"])] = s["selected_folder"]
    elif i == 5 or i == 11: s["menu"] = False
    elif i == 6:
        s["previous_chat"] = s["chat"]
        s["chat"] = len(s["conversations"])
        s["conversations"].append([])
        s["sent"], s["retried"] = "", False
        s["selected_folder"] = None
    elif i == 9: s["retried"] = True
    elif i == 30: s["task_mode"] = False
    elif i == 31: s["task_mode"] = True
    elif i == 32: s["selected_folder"] = None
    elif i == 33: s["folder_menu"] = True
    elif i == 40: s["pending_sheet"] = False
    elif i == 41: s.setdefault("conv_approved", {})[str(s["chat"])] = True
    elif i == 50:
        s["draft"] = "@GitHub MCP Server"
        s["mention_popover"] = False
    elif 200 <= i < 299:
        s["selected_folder"] = s["recent_folders"][i - 200]
        s["folder_menu"] = False
        s["pending_sheet"] = True
    elif i >= 100:
        if s.get("resume_case") != "stuck":
            s["chat"] = i - 100
            history = s["conversations"][s["chat"]]
            s["sent"] = history[-1] if history else ""
            s["retried"] = True
    print('{"accepted":true}')
else:
    raise AssertionError(method)
path.write_text(json.dumps(s))
