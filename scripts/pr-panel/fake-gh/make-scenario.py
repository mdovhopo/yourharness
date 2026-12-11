#!/usr/bin/env -S python3 -I
"""Scenario generator for scripts/pr-panel/fake-gh/gh.

Generates offline scenario files mirroring the field shapes of `forge::mock_pulls`
(crates/yh-core/src/forge.rs), enriched with PR detail fields so every `gh`
command YourHarness runs works end to end without network access.

Scenarios:
  few      3 unrelated open PRs
  many     200 unrelated open PRs across 3 repos, long titles & branch names
  stack30  1 GitHub stack of 30 layers (5 merged, 25 open)
  forks    3 branch-inferred forked stacks with multiple lanes (up to 4 lanes)
  mixed    all of the above + 40 merged/closed PRs + 20 mentioned PRs

Usage:
  make-scenario.py <scenario> [-o <out.json>] [--viewer <login>]
  make-scenario.py --all <out-dir> [--viewer <login>]
  make-scenario.py --list
"""

import argparse
import datetime
import json
import os
import sys

SCENARIOS = ("few", "many", "stack30", "forks", "mixed")

REPO_API = "github.com/acme/api"
REPO_WEB = "github.com/acme/web"
REPO_INFRA = "github.com/acme/infra"
REPO_DOCS = "github.com/acme/docs"
REPOS_THREE = (REPO_API, REPO_WEB, REPO_INFRA)

DEFAULT_ANCHOR = datetime.datetime(2026, 12, 12, 0, 0, 0, tzinfo=datetime.timezone.utc)

DOMAINS = (
    "authentication",
    "billing-reconciliation",
    "distributed-cache-invalidation",
    "incremental-search-indexing",
    "realtime-sync-engine",
    "streaming-data-export",
    "workspace-permission-audit",
    "webhook-delivery-retries",
    "observability-trace-sampling",
    "tenant-isolation-boundaries",
    "multipart-attachment-uploads",
    "background-job-scheduling",
    "rate-limiter-token-buckets",
    "schema-migration-orchestrator",
    "edge-routing-failover",
)

ACTIONS = (
    "Refactor and harden",
    "Optimize throughput and memory footprint in",
    "Eliminate race conditions and deadlocks during",
    "Add end-to-end backpressure and structured telemetry for",
    "Migrate legacy synchronous handlers to batched pipelines in",
    "Prevent stale snapshot reads and retry storms across",
)

TEAMMATES = ("alice", "bob", "carol", "dave", "erin", "frank")

FLAVORS = (
    {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN"},
    {"review": "required", "checks": "pending", "mergeStatus": "BLOCKED"},
    {"review": "changesRequested", "checks": "failing", "mergeStatus": "DIRTY"},
    {"draft": True, "review": "none", "checks": "pending", "mergeStatus": "DRAFT"},
    {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN", "autoMerge": True},
    {"review": "required", "checks": "passing", "mergeStatus": "BEHIND"},
    {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN", "mergeQueue": True},
    {"review": "none", "checks": "none", "mergeStatus": "UNSTABLE"},
)


def iso_z(dt):
    return dt.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def make_pr(
    number,
    repo,
    title,
    head,
    base="main",
    state="open",
    viewer="dev-you",
    author=None,
    mine=True,
    review_requested=False,
    age_minutes=30,
    anchor=DEFAULT_ANCHOR,
    draft=False,
    review="none",
    checks="none",
    merge_status=None,
    auto_merge=False,
    merge_queue=False,
    stack=None,
    mentioned=False,
    labels=None,
    with_details=False,
):
    if author is None:
        author = viewer if mine else TEAMMATES[number % len(TEAMMATES)]
    updated_dt = anchor - datetime.timedelta(minutes=age_minutes)
    created_dt = updated_dt - datetime.timedelta(hours=3)
    updated_at = iso_z(updated_dt)
    created_at = iso_z(created_dt)
    merged_at = updated_at if state == "merged" else None
    url = f"https://{repo}/pull/{number}"

    if merge_status is None:
        merge_status = "DRAFT" if draft else "CLEAN"

    entry = {
        "repo": repo,
        "number": number,
        "title": title,
        "body": f"Automated fixture for {repo}#{number} (`{head}` -> `{base}`).",
        "head": head,
        "base": base,
        "draft": draft,
        "review": review,
        "checks": checks,
        "state": state,
        "author": author,
        "mine": mine,
        "reviewRequested": review_requested,
        "mergeStatus": merge_status,
        "autoMerge": auto_merge,
        "mergeQueue": merge_queue,
        "ageMinutes": age_minutes,
        "createdAt": created_at,
        "updatedAt": updated_at,
        "labels": labels if labels is not None else [],
        "additions": 20 + (number * 7) % 180,
        "deletions": 5 + (number * 3) % 60,
        "changedFiles": 1 + number % 8,
        "commits": 1 + number % 4,
    }
    if merged_at is not None:
        entry["mergedAt"] = merged_at
    if stack is not None:
        entry["stack"] = stack
    if mentioned:
        entry["mentioned"] = True

    if with_details:
        reviewer = TEAMMATES[(number + 1) % len(TEAMMATES)]
        entry["comments"] = [
            {
                "author": {"login": reviewer},
                "body": f"Checked {repo}#{number} locally; metrics look solid.",
                "createdAt": iso_z(updated_dt - datetime.timedelta(minutes=20)),
                "url": f"{url}#issuecomment-{number}01",
                "isMinimized": False,
            }
        ]
        if review == "approved":
            entry["reviews"] = [
                {
                    "author": {"login": reviewer},
                    "body": "LGTM!",
                    "state": "APPROVED",
                    "submittedAt": iso_z(updated_dt - datetime.timedelta(minutes=10)),
                }
            ]
        elif review == "changesRequested":
            entry["reviews"] = [
                {
                    "author": {"login": reviewer},
                    "body": "Please add a regression test for the error path.",
                    "state": "CHANGES_REQUESTED",
                    "submittedAt": iso_z(updated_dt - datetime.timedelta(minutes=10)),
                }
            ]
        entry["codeComments"] = [
            {
                "user": {"login": reviewer},
                "body": "Consider hoisting this allocation outside the hot loop.",
                "created_at": iso_z(updated_dt - datetime.timedelta(minutes=15)),
                "path": f"src/module_{number % 10}.rs",
                "line": 42,
                "original_line": 42,
                "html_url": f"{url}#discussion_r{number}01",
            }
        ]
        entry["files"] = [
            {
                "filename": f"src/module_{number % 10}.rs",
                "status": "modified",
                "additions": 12,
                "deletions": 4,
                "patch": "@@ -38,6 +38,14 @@ fn run() {\n     let prev = load();\n-    old_step(prev);\n+    let next = prepare(prev);\n+    new_step(next);\n }\n",
            },
            {
                "filename": f"tests/module_{number % 10}_test.rs",
                "status": "added",
                "additions": 18,
                "deletions": 0,
                "patch": "@@ -0,0 +1,18 @@\n+#[test]\n+fn works() {\n+    assert!(true);\n+}\n",
            },
        ]
    return entry


def build_few(viewer, anchor):
    """3 unrelated open PRs (numbers 101..103)."""
    return [
        make_pr(
            101,
            REPO_API,
            "Add exponential backoff to billing webhook dispatcher",
            "feature/billing-webhook-backoff",
            viewer=viewer,
            mine=True,
            review="approved",
            checks="passing",
            merge_status="CLEAN",
            auto_merge=True,
            age_minutes=15,
            anchor=anchor,
            labels=["backend", "reliability"],
            with_details=True,
        ),
        make_pr(
            102,
            REPO_API,
            "WIP: stream large export payloads without buffering in memory",
            "draft/streaming-export-pipeline",
            viewer=viewer,
            mine=True,
            draft=True,
            review="none",
            checks="pending",
            merge_status="DRAFT",
            age_minutes=45,
            anchor=anchor,
            labels=["performance"],
            with_details=True,
        ),
        make_pr(
            103,
            REPO_API,
            "Validate OAuth callback state parameter before session write",
            "fix/oauth-callback-state-validation",
            viewer=viewer,
            author="alice",
            mine=False,
            review_requested=True,
            review="required",
            checks="failing",
            merge_status="BLOCKED",
            age_minutes=90,
            anchor=anchor,
            labels=["security"],
            with_details=True,
        ),
    ]


def build_many(viewer, anchor):
    """200 unrelated open PRs across 3 repos with long titles and branch names (1001..1200)."""
    out = []
    for i in range(200):
        num = 1001 + i
        repo = REPOS_THREE[i % 3]
        domain = DOMAINS[i % len(DOMAINS)]
        action = ACTIONS[i % len(ACTIONS)]
        flavor = FLAVORS[i % len(FLAVORS)]
        mine = (i % 3) != 2
        review_req = (not mine) and (i % 6 == 2)
        title = (
            f"{action} {domain.replace('-', ' ')} across multi-region workers "
            f"and fallback coordinators for shard group {i + 1:03d} (#{num})"
        )
        head = (
            f"feature/platform-team/yh-{num:04d}-{domain}-"
            f"coordinator-rollout-phase-{(i % 5) + 1}-partition-{i + 1:03d}"
        )
        out.append(
            make_pr(
                num,
                repo,
                title,
                head,
                base="main",
                state="open",
                viewer=viewer,
                mine=mine,
                review_requested=review_req,
                age_minutes=20 + i * 11,
                anchor=anchor,
                draft=flavor.get("draft", False),
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False),
                merge_queue=flavor.get("mergeQueue", False),
                labels=[domain.split("-")[0], "scale-test"],
                with_details=(i < 3),
            )
        )
    return out


def build_stack30(viewer, anchor):
    """One GitHub stack (#42) of 30 layers in acme/api, layers 1..5 merged, 6..30 open (2001..2030)."""
    size = 30
    merged_count = 5
    stack_num = 42
    out = []
    for pos in range(1, size + 1):
        num = 2000 + pos
        head = f"stack/42-layer-{pos:02d}-{DOMAINS[(pos - 1) % len(DOMAINS)]}"
        if pos <= merged_count + 1:
            # Merged layers targeted main; first open layer (pos=6) retargeted onto main.
            base = "main"
        else:
            prev_domain = DOMAINS[(pos - 2) % len(DOMAINS)]
            base = f"stack/42-layer-{pos - 1:02d}-{prev_domain}"
        state = "merged" if pos <= merged_count else "open"
        if state == "merged":
            flavor = {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN"}
        elif pos <= 10:
            flavor = {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN", "autoMerge": (pos == 6)}
        elif pos <= 15:
            flavor = {"review": "required", "checks": "passing", "mergeStatus": "BLOCKED"}
        elif pos <= 20:
            flavor = FLAVORS[(pos - 1) % len(FLAVORS)]
        elif pos <= 25:
            flavor = {"review": "required", "checks": "pending", "mergeStatus": "BEHIND"}
        else:
            flavor = {"draft": True, "review": "none", "checks": "pending", "mergeStatus": "DRAFT"}
        out.append(
            make_pr(
                num,
                REPO_API,
                f"[Stack #42 {pos:02d}/{size}] {ACTIONS[(pos - 1) % len(ACTIONS)]} {DOMAINS[(pos - 1) % len(DOMAINS)].replace('-', ' ')}",
                head,
                base=base,
                state=state,
                viewer=viewer,
                mine=True,
                age_minutes=300 - pos * 8 if state == "open" else 1440 + (merged_count - pos) * 30,
                anchor=anchor,
                draft=flavor.get("draft", False),
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False),
                merge_queue=flavor.get("mergeQueue", False),
                stack={"number": stack_num, "size": size, "position": pos},
                labels=["stacked-pr"],
                with_details=(pos in (1, 6, 30)),
            )
        )
    return out


def build_forks(viewer, anchor):
    """Branch-inferred stacks with nested & sibling forks across 3 repos (3001..3029)."""
    out = []
    num = 3001

    # Stack A (acme/api): 14 PRs, nested forks up to 4 lanes
    api_edges = [
        ("01-core-schema", "main", "Define normalized storage schema"),
        ("02-query-planner", "01-core-schema", "Add cost-based query planner"),
        ("03-batch-executor", "02-query-planner", "Implement batched graph executor"),
        ("04-cache-layer", "03-batch-executor", "Add read-through LRU cache layer"),
        ("05-streaming-api", "04-cache-layer", "Expose streaming response endpoint"),
        ("06-telemetry", "05-streaming-api", "Wire OpenTelemetry spans into executor"),
        # Fork 1 off 01 (lane 1)
        ("01b-migration-cli", "01-core-schema", "CLI tool for zero-downtime schema backfill"),
        ("01c-migration-dryrun", "01b-migration-cli", "Dry-run diff output for schema backfill"),
        # Fork 2 off 02 (lane 1), with nested fork off it (lane 2) and sub-fork (lane 3)
        ("02b-explain-output", "02-query-planner", "Emit human-readable EXPLAIN plans"),
        ("02c-explain-json", "02b-explain-output", "Add JSON formatter for EXPLAIN output"),
        ("02d-explain-bench", "02c-explain-json", "Benchmark planner regression suite"),
        ("02b1-cost-overrides", "02b-explain-output", "Allow per-query planner cost hints"),
        ("02b2-hint-validator", "02b1-cost-overrides", "Validate planner hints before execution"),
        ("02b1a-hint-docs", "02b1-cost-overrides", "Document supported planner hint pragmas"),
        # Fork 3 off 04 (reuses lane 1)
        ("04b-cache-metrics", "04-cache-layer", "Export cache hit ratio Prometheus counters"),
    ]
    for idx, (h, b, title) in enumerate(api_edges):
        flavor = FLAVORS[idx % len(FLAVORS)]
        head = f"fork-a/{h}"
        base = "main" if b == "main" else f"fork-a/{b}"
        out.append(
            make_pr(
                num,
                REPO_API,
                f"Fork A: {title}",
                head,
                base=base,
                state="open",
                viewer=viewer,
                mine=True,
                age_minutes=200 - idx * 6,
                anchor=anchor,
                draft=flavor.get("draft", False),
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False),
                merge_queue=flavor.get("mergeQueue", False),
                labels=["fork-stack"],
                with_details=(idx == 0),
            )
        )
        num += 1

    # Stack B (acme/web): 9 PRs, 3 sibling forks off root (3 lanes)
    web_edges = [
        ("01-tokens", "main", "Introduce semantic spacing and color tokens"),
        ("02-sidebar", "01-tokens", "Apply semantic tokens to right sidebar"),
        ("03-sidebar-virtual", "02-sidebar", "Virtualize long sidebar lists"),
        ("04-sidebar-a11y", "03-sidebar-virtual", "Add VoiceOver landmarks to sidebar rows"),
        ("02b-composer", "01-tokens", "Apply semantic tokens to message composer"),
        ("03b-composer-chips", "02b-composer", "Compact attachment chips in composer"),
        ("02c-settings", "01-tokens", "Apply semantic tokens to Settings window"),
        ("03c-settings-search", "02c-settings", "Add instant filter to Settings sections"),
        ("04c-settings-shortcuts", "03c-settings-search", "Keyboard navigation in Settings filter"),
    ]
    for idx, (h, b, title) in enumerate(web_edges):
        flavor = FLAVORS[(idx + 2) % len(FLAVORS)]
        head = f"fork-b/{h}"
        base = "main" if b == "main" else f"fork-b/{b}"
        out.append(
            make_pr(
                num,
                REPO_WEB,
                f"Fork B: {title}",
                head,
                base=base,
                state="open",
                viewer=viewer,
                mine=True,
                age_minutes=180 - idx * 7,
                anchor=anchor,
                draft=flavor.get("draft", False),
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False),
                merge_queue=flavor.get("mergeQueue", False),
                labels=["ui", "fork-stack"],
                with_details=(idx == 0),
            )
        )
        num += 1

    # Stack C (acme/infra): 5 PRs, 2 lanes with long branch names
    infra_edges = [
        ("01-cluster-autoscaler-baseline-configuration", "main", "Baseline cluster autoscaler node group limits"),
        ("02-cluster-autoscaler-spot-instance-fallback", "01-cluster-autoscaler-baseline-configuration", "Add spot-instance fallback pool with drain hooks"),
        ("03-cluster-autoscaler-pod-disruption-budgets", "02-cluster-autoscaler-spot-instance-fallback", "Enforce pod disruption budgets during scale-down"),
        ("02b-cluster-autoscaler-gpu-taints-and-tolerations", "01-cluster-autoscaler-baseline-configuration", "Isolate GPU workloads with dedicated taints"),
        ("03b-cluster-autoscaler-gpu-warmup-daemonset", "02b-cluster-autoscaler-gpu-taints-and-tolerations", "Pre-pull inference container layers on GPU nodes"),
    ]
    for idx, (h, b, title) in enumerate(infra_edges):
        flavor = FLAVORS[(idx + 4) % len(FLAVORS)]
        head = f"fork-c/{h}"
        base = "main" if b == "main" else f"fork-c/{b}"
        out.append(
            make_pr(
                num,
                REPO_INFRA,
                f"Fork C: {title}",
                head,
                base=base,
                state="open",
                viewer=viewer,
                mine=True,
                age_minutes=150 - idx * 9,
                anchor=anchor,
                draft=flavor.get("draft", False),
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False),
                merge_queue=flavor.get("mergeQueue", False),
                labels=["infra", "fork-stack"],
                with_details=(idx == 0),
            )
        )
        num += 1

    return out


def build_finished_40(viewer, anchor):
    """40 merged/closed PRs (28 merged, 12 closed; numbers 4001..4040)."""
    out = []
    for i in range(40):
        num = 4001 + i
        repo = REPOS_THREE[i % 3]
        domain = DOMAINS[(i * 2) % len(DOMAINS)]
        state = "closed" if i % 10 in (2, 5, 8) else "merged"
        out.append(
            make_pr(
                num,
                repo,
                f"{'Ship' if state == 'merged' else 'Abandon prototype for'} {domain.replace('-', ' ')} (#{num})",
                f"done/{state}-{domain}-{num}",
                base="main",
                state=state,
                viewer=viewer,
                mine=True,
                review="approved" if state == "merged" else "none",
                checks="passing" if state == "merged" else "failing",
                merge_status="CLEAN",
                age_minutes=600 + i * 95,
                anchor=anchor,
                labels=[state],
                with_details=(i == 0),
            )
        )
    return out


def build_mentioned_20(viewer, anchor):
    """20 mentioned PRs across repos (numbers 5001..5020), mix of open/merged/closed."""
    repos = (REPO_API, REPO_WEB, REPO_INFRA, REPO_DOCS)
    out = []
    for i in range(20):
        num = 5001 + i
        repo = repos[i % len(repos)]
        domain = DOMAINS[(i * 3) % len(DOMAINS)]
        state = "open" if i < 12 else ("merged" if i < 17 else "closed")
        flavor = FLAVORS[i % len(FLAVORS)] if state == "open" else {"review": "approved", "checks": "passing", "mergeStatus": "CLEAN"}
        out.append(
            make_pr(
                num,
                repo,
                f"Referenced PR: {ACTIONS[i % len(ACTIONS)]} {domain.replace('-', ' ')} (#{num})",
                f"external/ref-{domain}-{num}",
                base="main",
                state=state,
                viewer=viewer,
                author=TEAMMATES[i % len(TEAMMATES)],
                mine=False,
                review_requested=(state == "open" and i % 4 == 0),
                age_minutes=90 + i * 45,
                anchor=anchor,
                draft=flavor.get("draft", False) if state == "open" else False,
                review=flavor.get("review", "none"),
                checks=flavor.get("checks", "none"),
                merge_status=flavor.get("mergeStatus"),
                auto_merge=flavor.get("autoMerge", False) if state == "open" else False,
                merge_queue=flavor.get("mergeQueue", False) if state == "open" else False,
                mentioned=True,
                labels=["mentioned"],
                with_details=(i == 0),
            )
        )
    return out


def build_scenario(name, viewer="dev-you", anchor=DEFAULT_ANCHOR):
    if name == "few":
        pulls = build_few(viewer, anchor)
        repo_keys = [REPO_API]
    elif name == "many":
        pulls = build_many(viewer, anchor)
        repo_keys = list(REPOS_THREE)
    elif name == "stack30":
        pulls = build_stack30(viewer, anchor)
        repo_keys = [REPO_API]
    elif name == "forks":
        pulls = build_forks(viewer, anchor)
        repo_keys = list(REPOS_THREE)
    elif name == "mixed":
        pulls = (
            build_few(viewer, anchor)
            + build_many(viewer, anchor)
            + build_stack30(viewer, anchor)
            + build_forks(viewer, anchor)
            + build_finished_40(viewer, anchor)
            + build_mentioned_20(viewer, anchor)
        )
        repo_keys = [REPO_API, REPO_WEB, REPO_INFRA, REPO_DOCS]
    else:
        raise ValueError(f"Unknown scenario: {name}")

    repos = {}
    for idx, rk in enumerate(repo_keys):
        repos[rk] = {
            "squashMergeAllowed": True,
            "mergeCommitAllowed": idx != 1,
            "rebaseMergeAllowed": True,
            "viewerDefaultMergeMethod": "SQUASH" if idx != 2 else "REBASE",
            "defaultBranch": "main",
        }

    issues = [
        {
            "repo": REPO_API,
            "number": 9001,
            "title": "Investigate intermittent timeout in billing worker pool",
            "body": "Tracking issue for worker pool timeouts observed under burst traffic.",
            "state": "open",
            "author": "alice",
        }
    ]

    return {
        "viewer": viewer,
        "loggedIn": True,
        "stackExtensionInstalled": True,
        "repos": repos,
        "unreachableRepos": [],
        "pulls": pulls,
        "issues": issues,
    }


def main():
    parser = argparse.ArgumentParser(description="Generate fake-gh scenarios for YourHarness.")
    parser.add_argument("scenario", nargs="?", choices=SCENARIOS, help="Scenario name to generate.")
    parser.add_argument("-o", "--output", help="Output JSON file path (default: stdout).")
    parser.add_argument("--all", metavar="DIR", help="Write all scenarios into DIR/<name>.json.")
    parser.add_argument("--viewer", default="dev-you", help="Signed-in GitHub login (default: dev-you).")
    parser.add_argument("--mock-list", action="store_true", help="Emit only the bare `pulls` array (YH_MOCK_PULLS list shape).")
    parser.add_argument("--list", action="store_true", help="List available scenario names and exit.")
    args = parser.parse_args()

    if args.list:
        for name in SCENARIOS:
            print(name)
        return 0

    if args.all:
        os.makedirs(args.all, exist_ok=True)
        for name in SCENARIOS:
            data = build_scenario(name, viewer=args.viewer)
            payload = data["pulls"] if args.mock_list else data
            dest = os.path.join(args.all, f"{name}.json")
            with open(dest, "w", encoding="utf-8") as fh:
                json.dump(payload, fh, indent=2)
                fh.write("\n")
        return 0

    if not args.scenario:
        parser.error("specify a scenario name, --all DIR, or --list")

    data = build_scenario(args.scenario, viewer=args.viewer)
    payload = data["pulls"] if args.mock_list else data
    encoded = json.dumps(payload, indent=2) + "\n"
    if args.output:
        parent = os.path.dirname(args.output)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(args.output, "w", encoding="utf-8") as fh:
            fh.write(encoded)
    else:
        sys.stdout.write(encoded)
    return 0


if __name__ == "__main__":
    sys.exit(main())
