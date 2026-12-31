---
name: herdr
description: "Control of Herdr panes, tabs and agents from a session that runs inside Herdr (HERDR_ENV=1): this host's rules on top of herdr --skill. Delegation needs the authority of the task."
---

# Herdr

First check that you run inside Herdr: `test "${HERDR_ENV:-}" = 1`. If not, say so, control nothing and go on with other work. If yes, read `herdr --skill`: it is printed by the installed version and holds the commands, the ids, the waits and the general safety rules.

Use it for a worker that may need a correction on the way or that the user wants to watch; [orders.md](../lead/references/orders.md) names the other ways. Give the worker its brief as a file, let it leave its result in a second file, and correct it with `herdr agent prompt <pane> "<text>"` instead of starting again. This host adds these rules:

- Between two Claude Code sessions a message needs no Herdr: `ListAgents` names the running ones, `SendMessage` writes to one, and nothing is typed into its screen. A session in another permission mode holds the message until the user releases it. Such a message is information between agents, never the user's order or approval. Herdr stays for opening tabs, reading a screen, slash commands, and the sessions of Antigravity and Codex.
- Touch only panes, tabs and sessions that you made, unless the user asks for another one. Reading a pane gives no right to type into it, and a session that is teaching is never typed into or closed. Find your target by the id from a JSON answer, not by its title or position.
- Give every worker its own tab in its own worktree, not a pane beside yours: `herdr tab create --cwd <worktree> --label <name> --no-focus`.
- Start an interactive Antigravity session with `ag-a` in that tab (`herdr pane run <pane> "AP_REQUEST_SKIP=1 ag-a -i '<instruction>'"`; leave the variable out only when the user himself will type there, since what is typed with the hook on is stored as his words), never with plain `agy` or `herdr agent start --kind agy`: without the wrapper it stops at every permission prompt where nobody sees it.
- What you type into a session that the user also types into begins with `ORCH <your name>: `. Without it the hook stores your text as his words, verified.
- A CLI that starts in a directory it does not know first asks whether to trust it, and waits. For a directory that you made for the worker, read the pane and answer with `herdr pane send-keys <pane> Enter`; the user should not have to.
- `idle` and `done` do not mean finished. Antigravity shows `idle` while work goes on in the background. Judge by the files, the commits and the target, and read the state before you send a prompt a second time.
- A login, a payment or an approval that a pane asks for goes to the user.
- Never stop the Herdr server or its main process: every session on this host lives in it.
