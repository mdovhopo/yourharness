#!/usr/bin/env python3
"""Dynamic / interactive edge-case tests for the YourHarness right-sidebar PRs tab.

Scenarios:
  zero-to-200-to-zero   : 0 PRs -> 200 PRs on refresh -> back to 0 PRs (both true empty & mock-only)
  branch-refresh-0-200  : 0 PRs on current branch -> edit mock.json to add PR on branch -> click Refresh
  sidebar-drag          : drag inspector-edge very narrow and very wide (top & scrolled)
  thread-switch         : switch quickly between 300-PR thread (scrolled) and 0-PR thread (+ 50-PR thread)
  refresh-removes-top   : scrolled to middle -> refresh removes PR #1, removes viewport-top PR, removes all PRs above
  window-resize-mid     : live NSWindow resize mid-scroll (YH_PERF resize w/ stub claude) + sidebar toggle squeeze
  fake-gh-edge          : fake-gh with stackExtensionInstalled + multi-line errors + partial NOT_FOUND
"""

import json
import os
import shutil
import signal
import sqlite3
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
BASE = os.path.join(ROOT, "test-harness-root", "extreme-small")
APP = os.environ.get("APP", os.path.join(ROOT, "test-harness-root", "pr-edge", "app", "YourHarness Next.app"))
OUT = os.path.abspath(sys.argv[1]) if len(sys.argv) > 1 else os.path.join(ROOT, "test-harness-root", "pr-edge", "out-dyn")
ONLY = set(sys.argv[2:]) if len(sys.argv) > 2 else None

sys.path.insert(0, HERE)
import scenarios as sc

PROJECT = sc.PROJECT
THREAD = sc.THREAD


def init_git_repo(repo_dir, branch="main"):
    if os.path.exists(repo_dir):
        shutil.rmtree(repo_dir)
    os.makedirs(repo_dir, exist_ok=True)
    cmds = [
        ["git", "init", "-q", "-b", "main"],
        ["git", "remote", "add", "origin", "https://github.com/acme/api.git"],
        ["git", "-c", "commit.gpgsign=false", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "init"],
    ]
    if branch != "main":
        cmds.append(["git", "checkout", "-q", "-b", branch])
    for c in cmds:
        subprocess.run(c, cwd=repo_dir, check=True)


def clone_data(data_dir):
    if os.path.exists(data_dir):
        shutil.rmtree(data_dir)
    subprocess.run(["cp", "-c", "-R", BASE, data_dir], check=True)


def kill_data_pids(data_dir):
    db_file = os.path.join(data_dir, "harness.sqlite")
    try:
        out = subprocess.check_output(["lsof", "-t", db_file], stderr=subprocess.DEVNULL).decode().strip()
        for line in out.splitlines():
            try:
                os.kill(int(line.strip()), signal.SIGTERM)
            except OSError:
                pass
    except subprocess.CalledProcessError:
        pass


def open_app(env_dict, log_path):
    open(log_path, "w").close()
    merged = {"YH_SCROLL_BARS": "always"}
    merged.update(env_dict)
    cmd = ["open", "-g", "-n"]
    for k, v in merged.items():
        cmd += ["--env", f"{k}={v}"]
    cmd += ["--stderr", log_path, APP]
    subprocess.run(cmd, check=True)


def wait_for_file(path, timeout=60):
    t0 = time.time()
    while time.time() - t0 < timeout:
        if os.path.exists(path) and os.path.getsize(path) > 0:
            return True
        time.sleep(0.25)
    return False


def set_transcript_urls(db_path, thread_id, urls):
    """Replace any injected PR-holder tool rows in `entries` with chunked rows containing `urls` (or remove if empty)."""
    db = sqlite3.connect(db_path, timeout=15)
    db.execute("PRAGMA busy_timeout = 10000")
    db.execute("delete from entries where thread_id = ? and id like 'EDGE-PR-INJECT-%'", (thread_id,))
    if urls:
        max_seq = db.execute("select coalesce(max(seq), -1) from entries where thread_id = ?", (thread_id,)).fetchone()[0]
        max_rev = db.execute("select coalesce(max(rev), 1) from entries").fetchone()[0]
        tool_input = json.dumps({"command": "gh pr create"})
        chunk_size = 40
        for idx in range(0, len(urls), chunk_size):
            chunk = urls[idx : idx + chunk_size]
            max_seq += 1
            max_rev += 1
            db.execute(
                """insert into entries
                   (thread_id, seq, id, kind, text, tool_name, tool_input, tool_result, tool_is_error, date, rev)
                   values (?, ?, ?, 'tool', '', 'Bash', ?, ?, 0, ?, ?)""",
                (thread_id, max_seq, f"EDGE-PR-INJECT-{idx}", tool_input, "\n".join(chunk), time.time(), max_rev),
            )
    cnt = db.execute("select count(*) from entries where thread_id = ?", (thread_id,)).fetchone()[0]
    db.execute("insert or replace into transcripts (thread_id, saved_at, entry_count) values (?, ?, ?)", (thread_id, time.time(), cnt))
    db.commit()
    db.close()


def seed_db(db_path, repo, scratch, width=360, worked=None, mentioned=None, extra_threads=None, selected=THREAD):
    links_tmp = os.path.join(scratch, "links_tmp.json")
    os.makedirs(scratch, exist_ok=True)
    with open(links_tmp, "w") as f:
        json.dump({"worked": worked or [], "mentioned": mentioned or [], "branch": "main", "local": None}, f)
    sc.seed(db_path, links_tmp, repo, scratch, width, extra_threads=extra_threads)
    if selected != THREAD:
        db = sqlite3.connect(db_path)
        db.execute("insert or replace into settings (key, value) values ('selectedThreadID', ?)", (json.dumps(selected).encode(),))
        db.commit()
        db.close()


def summarize_log(log_path, label):
    text = open(log_path, errors="replace").read()
    prs = [l for l in text.splitlines() if l.startswith("PRS ")]
    wheel = [l for l in text.splitlines() if l.startswith("WHEEL ")]
    actions = [l for l in text.splitlines() if l.startswith("ACTION ")]
    demo = [l for l in text.splitlines() if l.startswith("DEMO ") and ("no target" in l or "done" in l)]
    print(f"=== {label} ===")
    print(f"  PRS lines: {len(prs)}")
    for l in prs[:8]:
        print("   ", l[:160])
    if len(prs) > 8:
        print(f"    ... ({len(prs) - 8} more)")
        for l in prs[-3:]:
            print("   ", l[:160])
    for l in wheel:
        print("   ", l)
    for l in actions:
        print("   ", l[:160])
    for l in demo:
        print("   ", l)


def run_zero_to_200_to_zero():
    """Part A: True 0 -> 200 -> 0 via transcript row + mock.json edits between refreshes.
    Part B: Pure YH_MOCK_PULLS edit with 200 worked URLs: [] -> 200 PRs -> []."""
    # --- Part A ---
    d = os.path.join(OUT, "zero-to-200-to-zero")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=360, worked=[], mentioned=[])
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump([], f)

    pulls_200 = sc.singles(1, 200)
    urls_200 = [sc.pr_url(p["repo"], p["number"]) for p in pulls_200]

    s1 = os.path.join(d, "01-empty-start.png")
    s2 = os.path.join(d, "02-200-top.png")
    s3 = os.path.join(d, "03-200-bottom.png")
    s4 = os.path.join(d, "04-empty-back.png")
    for p in (s1, s2, s3, s4):
        if os.path.exists(p):
            os.remove(p)

    demo_path = os.path.join(d, "demo.json")
    with open(demo_path, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 3.5},
                    {"shot": s1},
                    {"wait": 2.5},
                    {"click": [1380, 53], "dur": 0.2, "after": 4.0},
                    {"shot": s2},
                    {"wheel": [1220, 450], "by": -200, "count": 160, "gap": 0.015, "glide": False},
                    {"wait": 0.8},
                    {"shot": s3},
                    {"wait": 2.5},
                    {"click": [1380, 53], "dur": 0.2, "after": 4.0},
                    {"shot": s4},
                ],
            },
            f,
            indent=2,
        )

    log_path = os.path.join(d, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo_path,
        },
        log_path,
    )

    if wait_for_file(s1, 30):
        # Switch from 0 -> 200!
        with open(mock_path, "w") as f:
            json.dump(pulls_200, f)
        set_transcript_urls(os.path.join(data, "harness.sqlite"), THREAD, urls_200)
        print("  [zero-to-200-to-zero] injected 200 PRs after 01-empty-start.png")
    if wait_for_file(s3, 45):
        # Switch from 200 -> 0!
        with open(mock_path, "w") as f:
            json.dump([], f)
        set_transcript_urls(os.path.join(data, "harness.sqlite"), THREAD, [])
        print("  [zero-to-200-to-zero] cleared back to 0 PRs after 03-200-bottom.png")
    wait_for_file(s4, 30)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "zero-to-200-to-zero (true empty)")
    shutil.rmtree(data, ignore_errors=True)

    # --- Part B: Pure YH_MOCK_PULLS edit (200 URLs in workedPullRequests, mock.json [] -> 200 -> []) ---
    d2 = os.path.join(OUT, "zero-to-200-mock-only")
    os.makedirs(d2, exist_ok=True)
    repo2 = os.path.join(d2, "repo")
    data2 = os.path.join(d2, "data")
    init_git_repo(repo2)
    clone_data(data2)
    seed_db(os.path.join(data2, "harness.sqlite"), repo2, os.path.join(d2, "scratch"), width=360, worked=urls_200, mentioned=[])
    mock2 = os.path.join(d2, "mock.json")
    with open(mock2, "w") as f:
        json.dump([], f)
    p1 = os.path.join(d2, "01-mock-empty.png")
    p2 = os.path.join(d2, "02-mock-200-top.png")
    p3 = os.path.join(d2, "03-mock-200-bottom.png")
    p4 = os.path.join(d2, "04-mock-empty-again.png")
    for p in (p1, p2, p3, p4):
        if os.path.exists(p):
            os.remove(p)
    demo2 = os.path.join(d2, "demo.json")
    with open(demo2, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 3.5},
                    {"shot": p1},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 4.0},
                    {"shot": p2},
                    {"wheel": [1220, 450], "by": -200, "count": 160, "gap": 0.015, "glide": False},
                    {"wait": 0.8},
                    {"shot": p3},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 4.0},
                    {"shot": p4},
                ],
            },
            f,
            indent=2,
        )
    log2 = os.path.join(d2, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data2,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock2,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "dark",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo2,
        },
        log2,
    )
    if wait_for_file(p1, 30):
        with open(mock2, "w") as f:
            json.dump(pulls_200, f)
    if wait_for_file(p3, 45):
        with open(mock2, "w") as f:
            json.dump([], f)
    wait_for_file(p4, 30)
    time.sleep(1.5)
    kill_data_pids(data2)
    summarize_log(log2, "zero-to-200-mock-only")
    shutil.rmtree(data2, ignore_errors=True)


def run_branch_refresh_0_200():
    """Repo is on branch `feature/live-branch`. Initially mock.json is [].
    Then mock.json gets a PR for `feature/live-branch` (plus a stack of 5).
    User clicks Refresh -> does it pick it up or does scan_project's 30s/120s cache block it?"""
    d = os.path.join(OUT, "branch-refresh-0-200")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo, branch="feature/live-branch")
    clone_data(data)
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=360, worked=[], mentioned=[])
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump([], f)

    s1 = os.path.join(d, "01-branch-empty.png")
    s2 = os.path.join(d, "02-after-refresh-click.png")
    for p in (s1, s2):
        if os.path.exists(p):
            os.remove(p)

    demo_path = os.path.join(d, "demo.json")
    with open(demo_path, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 4.5},
                    {"shot": s1},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 4.0},
                    {"shot": s2},
                ],
            },
            f,
            indent=2,
        )
    log_path = os.path.join(d, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo_path,
        },
        log_path,
    )
    if wait_for_file(s1, 30):
        new_pr = [sc.pr(777, "feature/live-branch", "main", title="New PR opened on current branch")]
        with open(mock_path, "w") as f:
            json.dump(new_pr, f)
    wait_for_file(s2, 30)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "branch-refresh-0-200")
    shutil.rmtree(data, ignore_errors=True)


def run_sidebar_drag():
    """Drag right sidebar very narrow (attempt <300) and very wide (attempt >960), both top and scrolled."""
    d = os.path.join(OUT, "sidebar-drag")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)

    p_badges, _ = sc.scenario("all-badges-narrow")
    p_forks, _ = sc.scenario("forks-6-lanes")
    p_long, _ = sc.scenario("extreme-lengths")
    # Renumber to avoid collisions
    pulls = []
    n = 1
    for p in p_badges + p_forks + p_long:
        q = dict(p)
        q["number"] = n
        pulls.append(q)
        n += 1
    urls = [sc.pr_url(p["repo"], p["number"]) for p in pulls]
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump(pulls, f, indent=1)
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=420, worked=urls, mentioned=[])

    s1 = os.path.join(d, "01-start-420.png")
    s2 = os.path.join(d, "02-dragged-very-narrow.png")
    s3 = os.path.join(d, "03-narrow-scrolled.png")
    s4 = os.path.join(d, "04-dragged-very-wide.png")
    s5 = os.path.join(d, "05-wide-top.png")
    for p in (s1, s2, s3, s4, s5):
        if os.path.exists(p):
            os.remove(p)

    demo_path = os.path.join(d, "demo.json")
    with open(demo_path, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 4.0},
                    {"shot": s1},
                    # Right sidebar width is 420 in 1400px window -> edge is at x=980. Drag right to x=1340 (attempt 60px wide)
                    {"drag": [980, 450, 1340, 450], "dur": 0.6},
                    {"wait": 0.6},
                    {"shot": s2},
                    # Wheel down while narrow
                    {"wheel": [1250, 450], "by": -120, "count": 80, "gap": 0.015, "glide": False},
                    {"wait": 0.6},
                    {"shot": s3},
                    # Now edge is at x=1100 (clamped to 300px wide). Drag far left to x=80 (attempt 1320px wide -> clamp 960)
                    {"drag": [1100, 450, 80, 450], "dur": 0.8},
                    {"wait": 0.6},
                    {"shot": s4},
                    # Wheel back up while wide
                    {"wheel": [900, 450], "by": 160, "count": 80, "gap": 0.015, "glide": False},
                    {"wait": 0.6},
                    {"shot": s5},
                ],
            },
            f,
            indent=2,
        )
    log_path = os.path.join(d, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo_path,
        },
        log_path,
    )
    wait_for_file(s5, 60)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "sidebar-drag")
    shutil.rmtree(data, ignore_errors=True)


def run_thread_switch():
    """Switch quickly between a 300-PR thread (scrolled to middle) and a 0-PR thread (+ 50-PR thread),
    testing both YH_THREAD_ACTIONS=next and rapid switching via YH_DEMO."""
    d = os.path.join(OUT, "thread-switch")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)

    # Pick 3 threads in Alpha (PROJECT) and make them the top 3 in Alpha by updatedAt
    db = sqlite3.connect(os.path.join(data, "harness.sqlite"))
    alpha_threads = [r[0] for r in db.execute("select id from threads where project_id = ? limit 3", (PROJECT,)).fetchall()]
    db.close()
    t300, t0, t50 = THREAD, [t for t in alpha_threads if t != THREAD][0], [t for t in alpha_threads if t != THREAD][1]

    pulls_300 = sc.singles(1, 300)
    pulls_50 = sc.singles(501, 50, repo=sc.WEB)
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump(pulls_300 + pulls_50, f)

    urls_300 = [sc.pr_url(p["repo"], p["number"]) for p in pulls_300]
    urls_50 = [sc.pr_url(p["repo"], p["number"]) for p in pulls_50]

    extra = {
        t300: dict(title="AA 300 PRs thread", pinned=True, updatedAt="2026-12-12T11:00:00Z", workedPullRequests=urls_300, pullRequests=[], footprint=[repo], writtenFootprint=[repo], workingDirectory=repo),
        t0: dict(title="AB 0 PRs thread", pinned=True, updatedAt="2026-12-12T10:59:00Z", workedPullRequests=[], pullRequests=[], footprint=[repo], writtenFootprint=[repo], workingDirectory=repo),
        t50: dict(title="AC 50 PRs thread", pinned=True, updatedAt="2026-12-12T10:58:00Z", workedPullRequests=urls_50, pullRequests=[], footprint=[repo], writtenFootprint=[repo], workingDirectory=repo),
    }
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=340, worked=urls_300, mentioned=[], extra_threads=extra, selected=t300)
    # Also update threads.updated_at column so ordering is deterministic
    db = sqlite3.connect(os.path.join(data, "harness.sqlite"))
    for idx, tid in enumerate([t300, t0, t50]):
        db.execute("update threads set updated_at = ? where id = ?", (1900000000.0 - idx * 60.0, tid))
    db.commit()
    db.close()

    # Subtest A: YH_WHEEL + YH_THREAD_ACTIONS (next, next, key:alt-cmd-up, next, key:alt-cmd-up)
    log_a = os.path.join(d, "actions.log")
    snap_a = os.path.join(d, "actions.png")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DRAFT_DELAY": "5",
            # Wheel starts at 5.5s, actions start at 5s -> let's use demo for ordered timing, and here wheel at 3s and actions at 7s?
            # Wait: both use YH_DRAFT_DELAY! So in Subtest A: scroll with YH_WHEEL (starts at 5.5s), while actions run at 5,6,7,8,9s (mid-scroll switching!).
            "YH_WHEEL": "1230,450,-160,60;1230,450,-160,60;1230,450,-160,60",
            "YH_THREAD_ACTIONS": "next,key:alt-cmd-up,next,key:alt-cmd-up,next,next",
            "YH_SNAPSHOT": snap_a,
            "YH_SNAPSHOT_DELAY": "4,6,8,10,13",
            "YH_SNAPSHOT_QUIT": "1",
        },
        log_a,
    )
    wait_for_file(os.path.join(d, "actions-13.png"), 45)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_a, "thread-switch (YH_THREAD_ACTIONS mid-scroll)")

    # Subtest B: Controlled YH_DEMO sequence: scroll 300-PR to middle -> switch to 0-PR -> back to 300-PR -> to 50-PR
    data_b = os.path.join(d, "data-b")
    clone_data(data_b)
    seed_db(os.path.join(data_b, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=340, worked=urls_300, mentioned=[], extra_threads=extra, selected=t300)
    db = sqlite3.connect(os.path.join(data_b, "harness.sqlite"))
    for idx, tid in enumerate([t300, t0, t50]):
        db.execute("update threads set updated_at = ? where id = ?", (1900000000.0 - idx * 60.0, tid))
    db.commit()
    db.close()

    shots = [os.path.join(d, name) for name in [
        "b01-300-scrolled.png",
        "b02-0-after-switch.png",
        "b03-300-returned.png",
        "b04-50-from-300.png",
    ]]
    for p in shots:
        if os.path.exists(p):
            os.remove(p)

    demo_b = os.path.join(d, "demo-b.json")
    with open(demo_b, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 4.0},
                    {"wheel": [1230, 450], "by": -160, "count": 90, "gap": 0.015, "glide": False},
                    {"wait": 0.6},
                    {"shot": shots[0]},
                    {"select": t0, "after": 0.4},
                    {"shot": shots[1]},
                    # Rapid bounce back and forth
                    {"select": t300, "after": 0.15},
                    {"select": t0, "after": 0.15},
                    {"select": t300, "after": 0.15},
                    {"select": t0, "after": 0.15},
                    {"select": t300, "after": 1.2},
                    {"shot": shots[2]},
                    # Wheel 300-PR down again, then jump straight to 50-PR thread
                    {"wheel": [1230, 450], "by": -160, "count": 100, "gap": 0.015, "glide": False},
                    {"wait": 0.4},
                    {"select": t50, "after": 1.5},
                    {"shot": shots[3]},
                ],
            },
            f,
            indent=2,
        )
    log_b = os.path.join(d, "demo-b.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data_b,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "dark",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo_b,
        },
        log_b,
    )
    wait_for_file(shots[-1], 60)
    time.sleep(1.5)
    kill_data_pids(data_b)
    summarize_log(log_b, "thread-switch (YH_DEMO rapid bounce)")
    shutil.rmtree(data, ignore_errors=True)
    shutil.rmtree(data_b, ignore_errors=True)


def run_refresh_removes_top():
    """Scrolled to middle of 80 PRs:
    Step 1: Remove PR #1 (index 0) -> refresh -> should keep middle PR anchored!
    Step 2: Mark PR #2 merged in mock.json -> refresh -> moves to bottom, keep middle anchored!
    Step 3: Remove ALL PRs #1..#50 (including viewport top & everything above it!) -> refresh -> check what happens when place_of returns None!"""
    d = os.path.join(OUT, "refresh-removes-top")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)

    pulls_80 = sc.singles(1, 80)
    urls_80 = [sc.pr_url(p["repo"], p["number"]) for p in pulls_80]
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump(pulls_80, f)

    # Put PRs in transcript `entries` (workedPullRequests empty) so we can truly remove PRs!
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=340, worked=[], mentioned=[])
    set_transcript_urls(os.path.join(data, "harness.sqlite"), THREAD, urls_80)

    s1 = os.path.join(d, "01-mid-before.png")
    s2 = os.path.join(d, "02-after-remove-pr1.png")
    s3 = os.path.join(d, "03-after-merge-pr2.png")
    s4 = os.path.join(d, "04-after-remove-all-above.png")
    for p in (s1, s2, s3, s4):
        if os.path.exists(p):
            os.remove(p)

    demo_path = os.path.join(d, "demo.json")
    with open(demo_path, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 4.0},
                    # Scroll to middle (~PR #30)
                    {"wheel": [1230, 450], "by": -100, "count": 28, "gap": 0.02, "glide": False},
                    {"wait": 0.8},
                    {"shot": s1},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 3.0},
                    {"shot": s2},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 3.0},
                    {"shot": s3},
                    {"wait": 2.0},
                    {"click": [1380, 53], "dur": 0.2, "after": 3.0},
                    {"shot": s4},
                ],
            },
            f,
            indent=2,
        )
    log_path = os.path.join(d, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DEMO": demo_path,
        },
        log_path,
    )

    if wait_for_file(s1, 30):
        # Remove PR #1 completely
        set_transcript_urls(os.path.join(data, "harness.sqlite"), THREAD, urls_80[1:])
        with open(mock_path, "w") as f:
            json.dump(pulls_80[1:], f)
        print("  [refresh-removes-top] removed PR #1")
    if wait_for_file(s2, 30):
        # Mark PR #2 merged in mock.json
        p_mod = [dict(p) for p in pulls_80[1:]]
        p_mod[0]["state"] = "merged"
        with open(mock_path, "w") as f:
            json.dump(p_mod, f)
        print("  [refresh-removes-top] marked PR #2 merged")
    if wait_for_file(s3, 30):
        # Remove PRs #1..#60 completely (leaving only #61..#80 -> place_of returns None!)
        set_transcript_urls(os.path.join(data, "harness.sqlite"), THREAD, urls_80[60:])
        with open(mock_path, "w") as f:
            json.dump(pulls_80[60:], f)
        print("  [refresh-removes-top] removed PRs #1..#60 (all above & including viewport top!)")

    wait_for_file(s4, 30)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "refresh-removes-top")
    shutil.rmtree(data, ignore_errors=True)


def run_window_resize_mid():
    """Test A: Narrow window (980x700) with inspectorWidth=480, scrolled to middle of 200 PRs:
    ToggleSidebar (ctrl-cmd-s) squeezes/widens the right sidebar via column_widths, plus inspector-edge drag mid-scroll.
    Test B: Live NSWindow resize (g_resize via YH_PERF with harmless stub claude) while PRs tab is scrolled to middle."""
    # --- Test A ---
    d = os.path.join(OUT, "window-resize-mid")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)
    pulls = sc.singles(1, 200)
    urls = [sc.pr_url(p["repo"], p["number"]) for p in pulls]
    mock_path = os.path.join(d, "mock.json")
    with open(mock_path, "w") as f:
        json.dump(pulls, f)
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=480, worked=urls, mentioned=[])

    shots = [os.path.join(d, n) for n in ["01-mid-before.png", "02-after-sidebar-toggle.png", "03-after-sidebar-back.png", "04-after-edge-squeeze.png", "05-after-wheel-end.png"]]
    for p in shots:
        if os.path.exists(p):
            os.remove(p)

    demo_path = os.path.join(d, "demo.json")
    with open(demo_path, "w") as f:
        json.dump(
            {
                "record": False,
                "quit": True,
                "lead": 1.0,
                "steps": [
                    {"wait": 4.0},
                    {"wheel": [800, 350], "by": -140, "count": 50, "gap": 0.015, "glide": False},
                    {"wait": 0.6},
                    {"shot": shots[0]},
                    # Hide left sidebar -> inspector widens from squeezed width back to 480
                    {"key": "ctrl-cmd-s", "after": 0.8},
                    {"shot": shots[1]},
                    # Show left sidebar again -> inspector squeezes again
                    {"key": "ctrl-cmd-s", "after": 0.8},
                    {"shot": shots[2]},
                    # Drag inspector-edge narrower while scrolled
                    {"drag": [560, 350, 680, 350], "dur": 0.5},
                    {"wait": 0.6},
                    {"shot": shots[3]},
                    # Wheel to bottom after resize
                    {"wheel": [830, 350], "by": -200, "count": 150, "gap": 0.015, "glide": False},
                    {"wait": 0.6},
                    {"shot": shots[4]},
                ],
            },
            f,
            indent=2,
        )
    log_path = os.path.join(d, "run.log")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": os.environ["PATH"],
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "980x700",
            "YH_DEMO": demo_path,
        },
        log_path,
    )
    wait_for_file(shots[-1], 60)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "window-resize-mid (column squeeze + drag)")
    shutil.rmtree(data, ignore_errors=True)

    # --- Test B: Live NSWindow resize via YH_PERF (resize only, harmless stub claude) ---
    d2 = os.path.join(OUT, "window-resize-live")
    os.makedirs(d2, exist_ok=True)
    stub_dir = os.path.join(HERE, "stub-bin")
    os.makedirs(stub_dir, exist_ok=True)
    claude_stub = os.path.join(stub_dir, "claude")
    with open(claude_stub, "w") as f:
        f.write("#!/bin/sh\nexit 0\n")
    os.chmod(claude_stub, 0o755)

    repo2 = os.path.join(d2, "repo")
    data2 = os.path.join(d2, "data")
    perf_out = os.path.join(d2, "perf")
    init_git_repo(repo2)
    clone_data(data2)
    # Seed Huge 01 (79CB9E86-830C-41C2-8DCC-69292F45E678) with 200 PRs and select it!
    huge01 = "79CB9E86-830C-41C2-8DCC-69292F45E678"
    seed_db(
        os.path.join(data2, "harness.sqlite"),
        repo2,
        os.path.join(d2, "scratch"),
        width=420,
        worked=[],
        mentioned=[],
        extra_threads={
            huge01: dict(workedPullRequests=urls, pullRequests=[], footprint=[repo2], writtenFootprint=[repo2], workingDirectory=repo2),
        },
        selected=huge01,
    )
    log2 = os.path.join(d2, "run.log")
    snap2 = os.path.join(d2, "live-resize.png")
    for p in os.listdir(d2):
        if p.startswith("live-resize"):
            os.remove(os.path.join(d2, p))
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data2,
            "YH_PATH": f"{stub_dir}:{os.environ['PATH']}",
            "YH_MOCK_PULLS": mock_path,
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "dark",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DRAFT_DELAY": "5",
            # Scroll to middle BEFORE resize phase starts (~5.5s), then wheel again after resize (~14s)
            "YH_WHEEL": "1190,450,-160,50;1190,450,-10,5",
            "YH_PERF": perf_out,
            "YH_PERF_PHASES": "stream-all-everything",
            "YH_PERF_ONLY": "resize",
            "YH_PERF_SECONDS": "12",
            "YH_PERF_QUIT": "1",
            "YH_SNAPSHOT": snap2,
            "YH_SNAPSHOT_DELAY": "6,10,16",
        },
        log2,
    )
    wait_for_file(os.path.join(d2, "live-resize-16.png"), 45)
    time.sleep(2.0)
    kill_data_pids(data2)
    summarize_log(log2, "window-resize-live (NSWindow g_resize mid-scroll)")
    shutil.rmtree(data2, ignore_errors=True)


def run_fake_gh_edge():
    """Fake-gh scenario with stackExtensionInstalled=True (shows Split into a Stack button!),
    narrow 300px sidebar, partial NOT_FOUND errors, and long multi-line error messages."""
    d = os.path.join(OUT, "fake-gh-edge")
    os.makedirs(d, exist_ok=True)
    repo = os.path.join(d, "repo")
    data = os.path.join(d, "data")
    init_git_repo(repo)
    clone_data(data)

    pulls, _ = sc.scenario("all-badges-narrow")
    scenario_obj = {
        "viewer": "you",
        "loggedIn": True,
        "stackExtensionInstalled": True,
        "repos": {"github.com/acme/api": {"squashMergeAllowed": True}},
        "unreachableRepos": [],
        "pulls": pulls,
    }
    scen_path = os.path.join(d, "scenario.json")
    with open(scen_path, "w") as f:
        json.dump(scenario_obj, f, indent=1)
    worked_urls = [sc.pr_url(p["repo"], p["number"]) for p in pulls] + [
        "https://github.com/acme/api/pull/404",
        "https://github.com/acme/private-unreachable/pull/500",
    ]
    seed_db(os.path.join(data, "harness.sqlite"), repo, os.path.join(d, "scratch"), width=300, worked=worked_urls, mentioned=[])
    fake_gh_dir = os.path.join(ROOT, "scripts", "pr-panel", "fake-gh")
    log_path = os.path.join(d, "run.log")
    snap = os.path.join(d, "fake-gh-300.png")
    open_app(
        {
            "YH_BACKGROUND": "1",
            "YH_CLI": "0",
            "YH_DATA_DIR": data,
            "YH_PATH": f"{fake_gh_dir}:{os.environ['PATH']}",
            "FAKE_GH_SCENARIO": scen_path,
            "FAKE_GH_LOG": os.path.join(d, "gh.jsonl"),
            "YH_NOTIFICATIONS": "log",
            "YH_AUTOMATIONS": "0",
            "YH_INSPECTOR_PANEL": "prs",
            "YH_PR_PANEL_LOG": "1",
            "YH_APPEARANCE": "light",
            "YH_WINDOW_SIZE": "1400x900",
            "YH_DRAFT_DELAY": "6",
            "YH_WHEEL": "1250,450,-40,20;1250,450,-160,120",
            "YH_SNAPSHOT": snap,
            "YH_SNAPSHOT_DELAY": "5,16",
            "YH_SNAPSHOT_QUIT": "1",
        },
        log_path,
    )
    wait_for_file(os.path.join(d, "fake-gh-300-16.png"), 45)
    time.sleep(1.5)
    kill_data_pids(data)
    summarize_log(log_path, "fake-gh-edge (Split into a Stack + errors at 300px)")
    shutil.rmtree(data, ignore_errors=True)


ALL_TESTS = {
    "zero-to-200-to-zero": run_zero_to_200_to_zero,
    "branch-refresh-0-200": run_branch_refresh_0_200,
    "sidebar-drag": run_sidebar_drag,
    "thread-switch": run_thread_switch,
    "refresh-removes-top": run_refresh_removes_top,
    "window-resize-mid": run_window_resize_mid,
    "fake-gh-edge": run_fake_gh_edge,
}

if __name__ == "__main__":
    os.makedirs(OUT, exist_ok=True)
    for name, fn in ALL_TESTS.items():
        if ONLY and name not in ONLY:
            continue
        print(f"\n>>> Running dynamic scenario: {name}")
        fn()
