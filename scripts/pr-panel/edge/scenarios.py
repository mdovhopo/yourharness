#!/usr/bin/env python3
"""Edge-case PR fixtures for hunting bugs in the YourHarness right-sidebar PRs tab.

Writes `<out_dir>/mock.json` (YH_MOCK_PULLS list format) and `<out_dir>/links.json`
for each scenario, plus optional `scenario.json` for fake-gh scenarios.
"""

import json
import os
import sqlite3
import sys

REPO = "github.com/acme/api"
WEB = "github.com/acme/web"
GHE_API = "ghe.acme.corp/acme/api"
GITLAB = "gitlab.com/acme/platform/backend"
GITLAB_WEB = "gitlab.com/acme/platform/frontend"

WORDS = [
    "login", "billing", "search", "cache", "sync", "export", "import", "onboarding",
    "settings", "theme", "upload", "webhooks", "metrics", "audit", "queue", "retry",
    "session", "invite", "profile", "avatar",
]

FLAVORS = [
    dict(review="approved", checks="passing"),
    dict(review="required", checks="pending"),
    dict(review="changesRequested", checks="failing", mergeStatus="DIRTY"),
    dict(draft=True, checks="pending"),
    dict(review="approved", checks="passing", autoMerge=True),
    dict(review="required", checks="passing", mergeStatus="BEHIND"),
    dict(mergeQueue=True, review="approved", checks="passing"),
    dict(review="changesRequested", checks="failing", mergeStatus="BLOCKED"),
    dict(),
]


def pr_url(repo, n):
    if "gitlab" in repo:
        return f"https://{repo}/-/merge_requests/{n}"
    return f"https://{repo}/pull/{n}"


def pr(n, head, base="main", repo=REPO, title=None, state="open", age=None, **extra):
    item = dict(
        repo=repo,
        number=n,
        title=title if title is not None else head.replace("-", " ").replace("/", ": ").capitalize(),
        head=head,
        base=base,
        state=state,
        author="you",
        mine=True,
        ageMinutes=age if age is not None else n * 7,
    )
    item.update(extra)
    return item


def singles(start, count, repo=REPO):
    out = []
    for i in range(count):
        n = start + i
        word = WORDS[i % len(WORDS)]
        out.append(pr(n, f"feature/{word}-{n}", repo=repo, title=f"Make {word} faster and easier ({n})", **FLAVORS[i % len(FLAVORS)]))
    return out


def github_stack(start, size, number, merged=0, repo=REPO, prefix="stack"):
    out = []
    for i in range(size):
        head = f"{prefix}/{number}-layer-{i + 1:02d}"
        base = "main" if i == 0 else f"{prefix}/{number}-layer-{i:02d}"
        state = "merged" if i < merged else "open"
        out.append(
            pr(
                start + i,
                head,
                base,
                repo=repo,
                title=f"Layer {i + 1} of {size} in {repo.split('/')[-1]} stack #{number}",
                state=state,
                stack=dict(number=number, size=size, position=i + 1),
                **(FLAVORS[i % len(FLAVORS)] if state == "open" else {}),
            )
        )
    return out


def make_6_lane_fork(start, prefix="fork6"):
    """Constructs an inferred branch stack requiring 6 simultaneous lanes in Lanes::Compact.

    Nested forks: main chain height 12 (lane 0), side S1 height 10 (lane 1),
    S2 height 8 (lane 2), S3 height 6 (lane 3), S4 height 4 (lane 4), S5 height 2 (lane 5).
    Also includes a 6-way sibling fanout near the bottom to stress branch curves.
    """
    edges = []
    # Main chain: m1..m12
    for i in range(1, 13):
        edges.append((f"m{i}", "main" if i == 1 else f"m{i - 1}"))
    # Side level 1 off m1: a1..a10 (height 10 < 11)
    for i in range(1, 11):
        edges.append((f"a{i}", "m1" if i == 1 else f"a{i - 1}"))
    # Side level 2 off a1: b1..b8 (height 8 < 9)
    for i in range(1, 9):
        edges.append((f"b{i}", "a1" if i == 1 else f"b{i - 1}"))
    # Side level 3 off b1: c1..c6 (height 6 < 7)
    for i in range(1, 7):
        edges.append((f"c{i}", "b1" if i == 1 else f"c{i - 1}"))
    # Side level 4 off c1: d1..d4 (height 4 < 5)
    for i in range(1, 5):
        edges.append((f"d{i}", "c1" if i == 1 else f"d{i - 1}"))
    # Side level 5 off d1: e1..e2 (height 2 < 3) -> lane 5 (6th lane!)
    edges.append(("e1", "d1"))
    edges.append(("e2", "e1"))
    # Extra leaf off e1 -> could open lane 6 (7th lane) if e2 height 1 == f1 height 1? No, tie goes to older, so f1 gets lane 6! Let's keep exactly 6 lanes first:
    # Add a couple sibling leaves off d2 (height 1 < 2, reuses lane 5)
    edges.append(("d2-leaf", "d2"))

    out = []
    for i, (h, b) in enumerate(edges):
        base = "main" if b == "main" else f"{prefix}/{b}-branch-name"
        extra = dict(FLAVORS[i % len(FLAVORS)])
        # Give lane-5 rows chips/badges to stress narrow width
        if h in ("e1", "e2", "d1", "c1"):
            extra = dict(mergeQueue=True, review="changesRequested", checks="failing", mergeStatus="DIRTY")
        out.append(
            pr(
                start + i,
                f"{prefix}/{h}-branch-name",
                base,
                title=f"Fork node {h.upper()} implementing complex multi-lane layout ({start + i})",
                **extra,
            )
        )
    return out


def scenario(name):
    worked, mentioned, local = [], [], None
    extra_worked_urls = []
    extra_mentioned_urls = []
    branch = "main"
    second_repo = None

    if name == "extreme-lengths":
        title_500 = (
            "Refactor authentication, session rotation, multi-tenant token validation, and distributed rate-limiting "
            "across API gateways, background workers, webhooks, and edge caches so that every request path handles "
            "expired credentials, key rollover, clock skew, partial network partitions, and retry storms gracefully "
            "without dropping in-flight streaming responses or leaking tenant metadata into shared observability logs "
            "— part 1 of the Q4 reliability initiative covering core middleware and storage layers [500 chars exact!!]"
        )
        assert len(title_500) >= 500, len(title_500)
        branch_200 = "feature/" + ("very-long-branch-segment-" * 8) + "end-200ch"
        branch_200 = branch_200[:200]
        base_200 = "release/" + ("winter-stabilization-train-" * 8)
        base_200 = base_200[:200]
        unbroken_500 = "SuperLongUnbrokenIdentifierWithoutAnySpacesOrHyphens" * 10
        worked = [
            pr(1, branch_200, base="main", title=title_500, review="changesRequested", checks="failing", mergeStatus="DIRTY", mergeQueue=True),
            pr(2, "feature/" + "x" * 192, base=base_200, title=unbroken_500, draft=True, checks="pending"),
            pr(3, branch_200, base=base_200, title=title_500, autoMerge=True, review="approved", checks="passing", stack=dict(number=99999, size=2, position=1)),
            pr(4, "stack/" + "y" * 194, base=branch_200, title=unbroken_500, review="required", checks="pending", mergeStatus="BEHIND", stack=dict(number=99999, size=2, position=2)),
        ]
        # Long repo path error entry
        extra_worked_urls.append("https://github.com/super-long-organization-name-that-overflows/extremely-long-repository-name-with-many-words/pull/987654321")
        mentioned = [
            pr(999999999, "m/" + "z" * 198, repo="github.com/mega-org/ultra-long-repo-name-here", title=title_500, review="approved", checks="passing"),
        ]

    elif name == "unicode-rtl-cjk":
        worked = [
            pr(1, "feat/emoji-🚀🔥👨‍👩‍👧‍👦-flag-🇺🇦", title="🚀✨ Launch 👨‍👩‍👧‍👦 family auth & 🇺🇦🇺🇳 flags with 1️⃣2️⃣3️⃣ keycaps 🧪🔬🎉", review="approved", checks="passing"),
            pr(2, "fix/rtl-العربية-עברית", title="إصلاح مشكلة تسجيل الدخول والمصادقة المتعددة في لوحة التحكم الرئيسية", review="required", checks="pending", mergeStatus="BEHIND"),
            pr(3, "feat/hebrew-תיקון", title="תיקון באג בתצוגת טקסט מימין לשמאל עם מספרים 12345 ו-API חדש", draft=True),
            pr(4, "feat/bidi-mix", title="Fix العربية (RTL) mixed with English #42 and עברית in PR title", autoMerge=True, review="approved", checks="passing"),
            pr(5, "feat/cjk-日本語-中文-한국어", title="認証フローとキャッシュ無効化のパフォーマンス改善および日本語・中文・한국어の折り返し検証テスト", review="changesRequested", checks="failing", mergeStatus="DIRTY"),
            pr(6, "feat/newlines-tabs", title="Line one of title\nLine two after newline\nLine three should not break layout\twith tab", checks="passing"),
            pr(7, "feat/combining", title="C\u0301o\u0308m\u0303b\u0304i\u0305n\u0306i\u0307n\u0308g\u0309 accents and z\u0336a\u0336l\u0336g\u0336o\u0336-lite text", mergeQueue=True, review="approved", checks="passing"),
            pr(8, "feat/empty-title", title="", review="required", checks="pending"),
            pr(9, "feat/whitespace-title", title="     ", draft=True),
            pr(10, "feat/zero-width", title="\u200b\u200c\u200dZero\u200bWidth\u200bChars & \u202eRTL-override test", checks="failing"),
        ]

    elif name == "thousand-prs":
        worked = singles(1, 1000)

    elif name == "stack-60":
        worked = github_stack(100, 60, number=7, merged=5)

    elif name == "stack-105":
        worked = github_stack(100, 105, number=12, merged=3)

    elif name == "stack-all-merged":
        # 10-layer GitHub stack where every single layer is merged
        worked = github_stack(100, 10, number=7, merged=10)
        # Plus a 5-layer inferred stack where every layer is merged
        for i in range(5):
            head = f"inferred/m-{i + 1}"
            base = "main" if i == 0 else f"inferred/m-{i}"
            worked.append(pr(200 + i, head, base, title=f"Merged inferred layer {i + 1}", state="merged", age=10 * (i + 1)))

    elif name == "stack-gaps":
        # Stack #7: size=8, positions 1, 2, 5, 7, 8 (all open; missing 3, 4, 6)
        for pos in [1, 2, 5, 7, 8]:
            worked.append(
                pr(
                    100 + pos,
                    f"gap7/layer-{pos:02d}",
                    "main" if pos == 1 else f"gap7/layer-{pos - 1:02d}",
                    title=f"Stack #7 pos {pos} of 8 (all open, gaps at 3,4,6)",
                    stack=dict(number=7, size=8, position=pos),
                    **FLAVORS[pos % len(FLAVORS)],
                )
            )
        # Stack #8: size=5, positions 2, 4, 5 (missing root pos 1 AND pos 3!)
        for pos in [2, 4, 5]:
            worked.append(
                pr(
                    200 + pos,
                    f"gap8/layer-{pos:02d}",
                    f"gap8/layer-{pos - 1:02d}",
                    title=f"Stack #8 pos {pos} of 5 (missing layer 1 & 3)",
                    stack=dict(number=8, size=5, position=pos),
                    review="approved",
                    checks="passing",
                )
            )
        # Stack #9: size=6, pos 1 merged, pos 2-3 missing, pos 4-6 open
        for pos, st in [(1, "merged"), (4, "open"), (5, "open"), (6, "open")]:
            worked.append(
                pr(
                    300 + pos,
                    f"gap9/layer-{pos:02d}",
                    "main" if pos == 1 else f"gap9/layer-{pos - 1:02d}",
                    title=f"Stack #9 pos {pos} of 6 ({st}, missing 2-3)",
                    state=st,
                    stack=dict(number=9, size=6, position=pos),
                    **(dict(review="required", checks="pending") if st == "open" else {}),
                )
            )
        # Stack #10: stale size=2 but 4 PRs present!
        for pos in [1, 2, 3, 4]:
            worked.append(
                pr(
                    400 + pos,
                    f"gap10/layer-{pos:02d}",
                    "main" if pos == 1 else f"gap10/layer-{pos - 1:02d}",
                    title=f"Stack #10 pos {pos} (stale size=2, 4 actual)",
                    stack=dict(number=10, size=2, position=pos),
                    review="approved",
                    checks="passing",
                )
            )
        # Stack #11: single-PR GitHub stack (size=1, pos=1)
        worked.append(
            pr(501, "gap11/only", "main", title="Stack #11 single-PR stack (size=1)", stack=dict(number=11, size=1, position=1), review="approved", checks="passing")
        )

    elif name == "same-stack-two-repos":
        # Two repos on github.com both having Stack #7
        worked = (
            github_stack(100, 4, number=7, merged=1, repo=REPO, prefix="api-stack")
            + github_stack(200, 3, number=7, merged=0, repo=WEB, prefix="web-stack")
            # Cross-host collision test: github.com/acme/api Stack #42 is ALL MERGED,
            # while ghe.acme.corp/acme/api Stack #42 is OPEN!
            # pulls.rs:284 omits host from stack_key ("acme/api#42")!
            + github_stack(300, 3, number=42, merged=3, repo=REPO, prefix="gh-merged")
            + github_stack(400, 2, number=42, merged=0, repo=GHE_API, prefix="ghe-open")
        )

    elif name == "forks-6-lanes":
        worked = make_6_lane_fork(400)

    elif name == "duplicates":
        base_prs = [
            pr(1, "feature/dup-a", title="Duplicate PR #1 (first mock entry)", review="approved", checks="passing"),
            # Second mock entry with SAME repo + number but different title/state!
            pr(1, "feature/dup-a", title="Duplicate PR #1 (SECOND mock entry)", state="merged"),
            pr(2, "feature/dup-b", title="PR #2 in both worked and mentioned", review="required", checks="pending"),
            pr(3, "feature/case-diff", title="PR #3 with mixed-case URL duplicate", draft=True),
            # Two different PRs in same stack with SAME position=2
            pr(10, "stack/p1", "main", title="Stack #5 pos 1", stack=dict(number=5, size=3, position=1), review="approved", checks="passing"),
            pr(11, "stack/p2-a", "stack/p1", title="Stack #5 pos 2 (PR #11)", stack=dict(number=5, size=3, position=2), review="required", checks="pending"),
            pr(12, "stack/p2-b", "stack/p1", title="Stack #5 pos 2 COLLISION (PR #12)", stack=dict(number=5, size=3, position=2), review="changesRequested", checks="failing"),
            pr(13, "stack/p3", "stack/p2-a", title="Stack #5 pos 3", stack=dict(number=5, size=3, position=3), review="approved", checks="passing"),
            # Two different open PRs with SAME head branch name + child based on it
            pr(20, "shared-head", "main", title="First PR with head=shared-head (#20)", review="approved", checks="passing"),
            pr(21, "shared-head", "main", title="Second PR with head=shared-head (#21)", review="required", checks="pending"),
            pr(22, "child-of-shared", "shared-head", title="Child stacked on shared-head (#22)", checks="passing"),
        ]
        worked = base_prs
        # Duplicate URLs in workedPullRequests and pullRequests
        extra_worked_urls = [
            pr_url(REPO, 1),  # exact dup
            "https://github.com/ACME/API/pull/3",  # case-diff dup
            pr_url(REPO, 1),  # triple dup
        ]
        extra_mentioned_urls = [
            pr_url(REPO, 2),  # already in worked
            pr_url(REPO, 2),  # dup in mentioned
        ]

    elif name == "mixed-errors":
        worked = singles(1, 3) + [
            pr(50, "fix/old-1", title="Merged PR #50", state="merged", age=120),
            pr(51, "fix/old-2", title="Closed PR #51", state="closed", age=240),
        ]
        # Worked PRs missing from mock.json -> error entries!
        extra_worked_urls = [
            pr_url(REPO, 404),
            pr_url(REPO, 500),
            "https://github.com/acme/private-repo-with-no-access/pull/403",
        ]
        mentioned = [
            pr(60, "feat/m1", repo=WEB, title="Mentioned open PR #60", review="approved", checks="passing"),
            pr(61, "feat/m2", repo=WEB, title="Mentioned merged PR #61", state="merged", age=60),
        ]
        # Mentioned PRs missing from mock.json -> error entries in Mentioned!
        extra_mentioned_urls = [
            pr_url(WEB, 404),
            pr_url(WEB, 503),
        ]

    elif name == "gitlab-mrs":
        worked = [
            pr(101, "feat/gl-auth", "main", repo=GITLAB, title="GitLab MR: Add OIDC login flow", review="approved", checks="passing"),
            pr(102, "feat/gl-draft", "main", repo=GITLAB, title="Draft: WIP database migration", draft=True, checks="pending"),
            pr(103, "feat/gl-stack-1", "main", repo=GITLAB, title="GitLab inferred stack layer 1", review="approved", checks="passing"),
            pr(104, "feat/gl-stack-2", "feat/gl-stack-1", repo=GITLAB, title="GitLab inferred stack layer 2", review="required", checks="pending", mergeStatus="BEHIND"),
            pr(105, "feat/gl-stack-3", "feat/gl-stack-2", repo=GITLAB, title="GitLab inferred stack layer 3", review="changesRequested", checks="failing", mergeStatus="DIRTY"),
            pr(106, "fix/gl-merged", "main", repo=GITLAB, title="GitLab MR merged", state="merged", age=90),
            pr(107, "fix/gl-closed", "main", repo=GITLAB, title="GitLab MR closed", state="closed", age=180),
        ]
        extra_worked_urls = [pr_url(GITLAB, 999)]  # error entry for GitLab MR
        mentioned = [
            pr(201, "feat/gl-ui", "main", repo=GITLAB_WEB, title="Mentioned GitLab MR in frontend", review="approved", checks="passing"),
        ]

    elif name == "all-badges-narrow":
        worked = [
            # ALL flags turned on at once!
            pr(
                1,
                "feat/all-flags-draft-queue-auto-dirty",
                title="Draft + Merge Queue + Auto-merge + Conflicts + Changes Requested + Failing Checks",
                draft=True,
                autoMerge=True,
                mergeQueue=True,
                mergeStatus="DIRTY",
                review="changesRequested",
                checks="failing",
            ),
            # Non-draft with Merge Queue + Auto-merge + Behind + Review required + Pending checks
            pr(
                2,
                "feat/queue-auto-behind-required-pending",
                title="In Merge Queue + Auto-merge + Behind base + Review required + Checks running",
                draft=False,
                autoMerge=True,
                mergeQueue=True,
                mergeStatus="BEHIND",
                review="required",
                checks="pending",
            ),
            # Auto-merge + Blocked + Approved + Passing checks
            pr(
                3,
                "feat/auto-blocked-approved-passing",
                title="Auto-merge + Blocked + Approved + Checks pass",
                draft=False,
                autoMerge=True,
                mergeQueue=False,
                mergeStatus="BLOCKED",
                review="approved",
                checks="passing",
            ),
            # Same inside a 3-layer stack with a fork (2 lanes)
            pr(
                10,
                "stack/all-1",
                "main",
                title="Stacked: Draft + Auto + Queue + Conflicts + Changes + Fail",
                draft=True,
                autoMerge=True,
                mergeQueue=True,
                mergeStatus="DIRTY",
                review="changesRequested",
                checks="failing",
            ),
            pr(
                11,
                "stack/all-2",
                "stack/all-1",
                title="Stacked: Queue + Behind + Required + Running",
                mergeQueue=True,
                autoMerge=True,
                mergeStatus="BEHIND",
                review="required",
                checks="pending",
            ),
            pr(
                12,
                "stack/all-side",
                "stack/all-1",
                title="Forked side: Auto-merge + Blocked + Changes + Fail",
                autoMerge=True,
                mergeStatus="BLOCKED",
                review="changesRequested",
                checks="failing",
            ),
            # Merged PR that also had draft/mergeQueue/failing checks
            pr(
                20,
                "feat/merged-with-flags",
                title="Merged PR with stale draft/failing/conflicts flags",
                state="merged",
                draft=True,
                mergeQueue=True,
                mergeStatus="DIRTY",
                review="changesRequested",
                checks="failing",
                age=60,
            ),
        ]

    elif name == "stack-cycles-and-weird":
        worked = [
            # 2-cycle: a -> b, b -> a
            pr(1, "cycle-a", "cycle-b", title="Cycle A (base=cycle-b)", review="approved", checks="passing"),
            pr(2, "cycle-b", "cycle-a", title="Cycle B (base=cycle-a)", review="required", checks="pending"),
            # 3-cycle: x -> y -> z -> x
            pr(3, "cycle-x", "cycle-z", title="3-Cycle X (base=cycle-z)", checks="passing"),
            pr(4, "cycle-y", "cycle-x", title="3-Cycle Y (base=cycle-x)", checks="passing"),
            pr(5, "cycle-z", "cycle-y", title="3-Cycle Z (base=cycle-y)", checks="passing"),
            # Self-loop: s -> s
            pr(6, "self-loop", "self-loop", title="Self-loop PR (head=base=self-loop)", draft=True),
            # Empty head and base
            pr(7, "", "", title="PR with empty head and base strings", checks="failing"),
            # Position 0 in stack
            pr(8, "pos0/a", "main", title="Stack with position=0", stack=dict(number=55, size=2, position=0)),
            pr(9, "pos0/b", "pos0/a", title="Stack with position=1", stack=dict(number=55, size=2, position=1)),
        ]

    elif name == "mentioned-only":
        # 0 worked PRs, 10 open mentioned PRs! Check header subtitle ("None open")
        mentioned = singles(600, 10, repo=WEB)

    else:
        raise SystemExit(f"unknown edge scenario: {name}")

    pulls = worked + mentioned
    worked_urls = [pr_url(p["repo"], p["number"]) for p in worked] + extra_worked_urls
    mentioned_urls = [pr_url(p["repo"], p["number"]) for p in mentioned] + extra_mentioned_urls
    links = {
        "worked": worked_urls,
        "mentioned": mentioned_urls,
        "branch": branch,
        "local": local,
    }
    return pulls, links


SCENARIOS = [
    "extreme-lengths",
    "unicode-rtl-cjk",
    "thousand-prs",
    "stack-60",
    "stack-105",
    "stack-all-merged",
    "stack-gaps",
    "same-stack-two-repos",
    "forks-6-lanes",
    "duplicates",
    "mixed-errors",
    "gitlab-mrs",
    "all-badges-narrow",
    "stack-cycles-and-weird",
    "mentioned-only",
]

PROJECT = "73AB4876-7734-47C1-87FD-E805EC99108D"
THREAD = "108E9A1B-CA41-4FD5-9A92-94B8EB18A40B"


def seed(db_path, links_path, repo, scratch, width, extra_threads=None):
    """Seeds a scratch extreme-small DB clone so all project paths point to scratch."""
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
    t.update(
        workedPullRequests=links["worked"],
        pullRequests=links["mentioned"],
        footprint=[repo],
        writtenFootprint=[repo],
        workingDirectory=repo,
        title="PR edge test",
    )
    db.execute("update threads set json = ? where id = ?", (json.dumps(t).encode(), THREAD))

    if extra_threads:
        for tid, updates in extra_threads.items():
            row = db.execute("select json from threads where id = ?", (tid,)).fetchone()
            if row:
                et = json.loads(row[0])
                et.update(updates)
                db.execute("update threads set json = ? where id = ?", (json.dumps(et).encode(), tid))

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
        raise SystemExit("usage: scenarios.py <scenario> <out_dir> | list | seed ...")
    name, out = sys.argv[1], sys.argv[2]
    pulls, links = scenario(name)
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "mock.json"), "w") as f:
        json.dump(pulls, f, indent=1, ensure_ascii=False)
    with open(os.path.join(out, "links.json"), "w") as f:
        json.dump(links, f, indent=1, ensure_ascii=False)
    print(f"{name}: {len(pulls)} mock PRs, {len(links['worked'])} worked, {len(links['mentioned'])} mentioned")
