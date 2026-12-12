#!/usr/bin/env python3
"""PR fixtures for the right sidebar's PRs tab, as `YH_MOCK_PULLS` reads them.

    python3 -I scripts/pr-panel/fixtures.py <scenario> <out dir>

writes `<out dir>/mock.json` (the mock file, 0.0.x's list form; see `forge::mock_pulls`) and
`<out dir>/links.json` (`{"worked": [urls], "mentioned": [urls], "branch": "<head>",
"local": <.git/gh-stack JSON or null>}`): what `scripts/pr-panel/run.sh` saves in the thread's
record (`workedPullRequests`, `pullRequests`), the branch its repo is on, and an unsubmitted
`gh stack` in it. `list` prints the scenarios. `gh-<name>` is fake-gh's scenario `<name>`
(`scripts/pr-panel/fake-gh/make-scenario.py`), written as `<out dir>/scenario.json` instead;
`ghmock-<name>` serves that scenario's PRs through YH_MOCK_PULLS.
"""

import json
import os
import sys

REPO = "github.com/acme/api"
WEB = "github.com/acme/web"

WORDS = [
    "login", "billing", "search", "cache", "sync", "export", "import", "onboarding", "settings", "theme",
    "upload", "webhooks", "metrics", "audit", "queue", "retry", "session", "invite", "profile", "avatar",
]
FLAVORS = [
    dict(review="approved", checks="passing"),
    dict(review="required", checks="pending"),
    dict(review="changesRequested", checks="failing", mergeStatus="DIRTY"),
    dict(draft=True, checks="pending"),
    dict(review="approved", checks="passing", autoMerge=True),
    dict(review="required", checks="passing", mergeStatus="BEHIND"),
    dict(mergeQueue=True, review="approved", checks="passing"),
    dict(),
]


def url(repo, n):
    return f"https://{repo}/pull/{n}"


def pr(n, head, base="main", repo=REPO, title=None, state="open", age=None, **extra):
    item = dict(repo=repo, number=n, title=title or head.replace("-", " ").replace("/", ": ").capitalize(), head=head, base=base, state=state, author="you", mine=True, ageMinutes=age if age is not None else n * 7)
    item.update(extra)
    return item


def singles(start, count, repo=REPO):
    out = []
    for i in range(count):
        n = start + i
        word = WORDS[i % len(WORDS)]
        out.append(pr(n, f"feature/{word}-{n}", repo=repo, title=f"Make {word} faster and easier ({n})", **FLAVORS[i % len(FLAVORS)]))
    return out


def github_stack(start, size, number, merged=0, prefix="stack"):
    out = []
    for i in range(size):
        head = f"{prefix}/{number}-layer-{i + 1:02d}"
        base = "main" if i == 0 else f"{prefix}/{number}-layer-{i:02d}"
        state = "merged" if i < merged else "open"
        out.append(pr(start + i, head, base, title=f"Layer {i + 1} of the {WORDS[number % len(WORDS)]} rewrite", state=state, stack=dict(number=number, size=size, position=i + 1), **(FLAVORS[i % len(FLAVORS)] if state == "open" else {})))
    return out


def forked_stack(start, prefix="tree"):
    """An inferred stack (base = another PR's head) with nested forks: four lanes."""
    edges = [("a", "main"), ("b", "a"), ("c", "b"), ("d", "c"), ("e", "d"), ("f", "e"), ("g", "f"), ("h", "g"), ("i", "h"), ("j", "i"), ("k", "j"), ("l", "k"),
             ("m", "a"), ("n", "m"),
             ("o", "c"), ("p", "o"), ("q", "p"), ("r", "o"), ("s", "r"), ("t", "r"), ("u", "t"),
             ("v", "f"), ("w", "v"), ("x", "w"), ("y", "v"), ("z", "y")]
    out = []
    for i, (h, b) in enumerate(edges):
        base = "main" if b == "main" else f"{prefix}/{b}"
        out.append(pr(start + i, f"{prefix}/{h}", base, title=f"Step {h.upper()} of the {prefix} work", **FLAVORS[i % len(FLAVORS)]))
    return out


def finished(start, count):
    out = []
    for i in range(count):
        n = start + i
        word = WORDS[(i * 3) % len(WORDS)]
        out.append(pr(n, f"fix/{word}-{n}", title=f"Fix {word} when the network drops ({n})", state="merged" if i % 3 else "closed", age=60 * (i + 1)))
    return out


def long_ones(start):
    long_title = "Rework how the whole application loads, caches, refreshes and invalidates user preferences, workspace settings and feature flags across every window"
    return [
        pr(start, "feature/an-extraordinarily-long-branch-name-that-goes-on-and-on-without-any-break-at-all", title=long_title, review="changesRequested", checks="failing", mergeStatus="BLOCKED"),
        pr(start + 1, "x" * 120, title="Supercalifragilisticexpialidocious" * 4, draft=True),
        pr(start + 2, "feature/short", base="release/2026-12-very-long-release-branch-name-for-the-winter-train", title=long_title + " " + long_title, autoMerge=True, review="approved", checks="passing"),
    ] + [dict(p, stack=dict(number=777, size=4, position=i + 1), head=f"stack/very-long-layer-name-number-{i + 1}-of-the-big-migration-effort", base="main" if i == 0 else f"stack/very-long-layer-name-number-{i}-of-the-big-migration-effort")
         for i, p in enumerate([pr(start + 10 + i, "", title=long_title) for i in range(4)])]


def fake_gh(name, out):
    """A scenario of scripts/pr-panel/fake-gh (`gh-mixed`, `gh-many`…): its file, for
    `FAKE_GH_SCENARIO`, and the links to save with the thread (those marked `mentioned` came up)."""
    import subprocess

    os.makedirs(out, exist_ok=True)
    file = os.path.join(out, "scenario.json")
    make = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake-gh", "make-scenario.py")
    subprocess.run([sys.executable, "-I", make, name, "-o", file], check=True, stdout=subprocess.DEVNULL)
    pulls = json.load(open(file))["pulls"]
    return pulls, {
        "worked": [url(p["repo"], p["number"]) for p in pulls if not p.get("mentioned")],
        "mentioned": [url(p["repo"], p["number"]) for p in pulls if p.get("mentioned")],
        "branch": "main",
        "local": None,
    }


def scenario(name, out=None):
    worked, mentioned, local = [], [], None
    if name.startswith("gh-"):
        return fake_gh(name[3:], out)
    if name.startswith("ghmock-"):
        # The same PRs through YH_MOCK_PULLS: tells the `gh` code path from the PRs themselves.
        return fake_gh(name[7:], out)
    if name == "one":
        worked = singles(1, 1)
    elif name == "five":
        worked = singles(1, 5)
    elif name == "forty":
        worked = singles(1, 40)
    elif name == "fifty":
        worked = singles(1, 50)
    elif name == "two-hundred":
        worked = singles(1, 200)
    elif name == "user-150":
        # A demanding user's thread: a 26-layer stack, PRs of theirs and of others (some asking
        # for their review), finished ones and ones that only came up: 150 in all.
        others = [dict(p, author=f"teammate{i % 4}", mine=False, reviewRequested=i % 3 == 0) for i, p in enumerate(singles(300, 30))]
        worked = github_stack(100, 26, 7, merged=2) + singles(1, 60) + others + finished(500, 20)
        mentioned = singles(600, 14, repo=WEB)
    elif name == "big-stack":
        worked = github_stack(100, 28, 7, merged=3)
    elif name == "stacks":
        worked = github_stack(100, 6, 1) + github_stack(200, 5, 2, merged=2) + github_stack(300, 4, 3) + forked_stack(400) + singles(1, 4)
    elif name == "forks":
        worked = forked_stack(400)
    elif name == "sections":
        worked = singles(1, 8) + finished(500, 35)
        mentioned = singles(600, 30, repo=WEB)
    elif name == "long":
        worked = long_ones(900) + finished(950, 3)
        mentioned = [pr(990, "y" * 80, repo=WEB, title="A mentioned PR with a remarkably long title that should cut off neatly at the edge of the sidebar")]
    elif name == "local":
        worked = singles(1, 3)
        local = {"stacks": [{"trunk": {"branch": "main"}, "branches": [{"branch": f"local/layer-{i + 1:02d}-with-a-longish-name"} | ({"pullRequest": {"number": 800 + i}} if i < 2 else {}) for i in range(12)]}]}
    elif name == "everything":
        worked = github_stack(100, 28, 7, merged=3) + github_stack(200, 5, 2) + forked_stack(400) + long_ones(900) + singles(1, 200) + finished(500, 40)
        mentioned = singles(600, 30, repo=WEB)
        local = {"stacks": [{"trunk": {"branch": "main"}, "branches": [{"branch": f"local/layer-{i + 1:02d}"} for i in range(6)]}]}
    else:
        raise SystemExit(f"unknown scenario {name}")
    pulls = worked + mentioned
    links = {
        "worked": [url(p["repo"], p["number"]) for p in worked] + ([url(REPO, 9999)] if name in ("sections", "everything") else []),
        "mentioned": [url(p["repo"], p["number"]) for p in mentioned],
        "branch": "local/layer-03-with-a-longish-name" if name == "local" else ("local/layer-02" if local else "main"),
        "local": local,
    }
    return pulls, links


SCENARIOS = ["one", "five", "forty", "fifty", "two-hundred", "user-150", "big-stack", "stacks", "forks", "sections", "long", "local", "everything"]

# The `extreme-small` preset's project Alpha and its smallest thread.
PROJECT = "73AB4876-7734-47C1-87FD-E805EC99108D"
THREAD = "108E9A1B-CA41-4FD5-9A92-94B8EB18A40B"


def seed(db_path, links_path, repo, scratch, width):
    """A data clone's thread made to have worked on the scenario's PRs, in `repo`; every
    project's folder moved to scratch ones so nothing reads outside the test's folder."""
    import sqlite3

    links = json.load(open(links_path))
    db = sqlite3.connect(db_path)
    for pid, raw in db.execute("select id, json from projects").fetchall():
        p = json.loads(raw)
        if pid == PROJECT:
            p["path"] = repo
        else:
            p["path"] = os.path.join(scratch, f"project-{pid[:8]}")
            os.makedirs(p["path"], exist_ok=True)
        db.execute("update projects set json = ? where id = ?", (json.dumps(p).encode(), pid))
    raw = db.execute("select json from threads where id = ?", (THREAD,)).fetchone()[0]
    t = json.loads(raw)
    t.update(workedPullRequests=links["worked"], pullRequests=links["mentioned"], footprint=[repo], writtenFootprint=[repo], workingDirectory=repo, title="PR panel test")
    db.execute("update threads set json = ? where id = ?", (json.dumps(t).encode(), THREAD))
    for key, value in [("selectedThreadID", THREAD), ("showsInspector", True), ("inspectorWidth", float(width))]:
        db.execute("insert or replace into settings (key, value) values (?, ?)", (key, json.dumps(value).encode()))
    db.commit()
    db.close()


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] == "list":
        print(" ".join(SCENARIOS))
        raise SystemExit
    if len(sys.argv) == 7 and sys.argv[1] == "seed":
        seed(*sys.argv[2:])
        raise SystemExit
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    name, out = sys.argv[1], sys.argv[2]
    pulls, links = scenario(name, out)
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "mock.json"), "w") as f:
        json.dump(pulls, f, indent=1)
    with open(os.path.join(out, "links.json"), "w") as f:
        json.dump(links, f, indent=1)
    print(f"{name}: {len(pulls)} PRs, {len(links['worked'])} worked, {len(links['mentioned'])} mentioned")
