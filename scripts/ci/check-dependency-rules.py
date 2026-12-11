#!/usr/bin/env python3
"""Fail when a capture-path crate depends on the UI framework, an async runtime or an
HTTP client through normal (non-dev, non-build) dependency edges, on any shipped target.

The rule table is in docs/DEVELOPMENT.md ("Dependency rules"); keep the two in step.
Usage: scripts/ci/check-dependency-rules.py [--metadata FILE]...
"""
import argparse
import json
import subprocess
import sys
from collections import deque

# Crates on the capture path: they must stay usable from a headless daemon, a CLI or a
# different UI, and must not stall a capture behind a runtime or network stack.
CAPTURE_CRATES = [
    "image-types",
    "screenshot",
    "screenshot-windows",
    "screenshot-x11",
    "screenshot-wayland",
    "screenshot-portal",
    "hdr",
    "platform",
    "session",
]

# Resolved separately: a target-specific edge (wgpu's wasm-only tokio, say) counts only
# where it is built.
TARGETS = [
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
    "aarch64-apple-darwin",
]

# Known violations, excluded until refactored. Each needs a reason and a tracking note in
# docs/DEVELOPMENT.md. They are still checked, so a new forbidden path is reported.
EXCLUDED = {
    # Recording capture. Both use `telemetry` (span propagation across worker threads),
    # whose OTLP exporter brings reqwest (blocking), hyper and tokio. Splitting the
    # exporter out of `telemetry` would remove these edges.
    "windows-capture": {"reqwest", "hyper", "tokio"},
    "recording-tools": {"reqwest", "hyper", "tokio"},
}

FORBIDDEN = {
    # UI framework.
    "rune": "UI framework",
    # Async runtimes. async-io (a reactor without a runtime, used by zbus) is allowed.
    "tokio": "async runtime",
    "async-std": "async runtime",
    "smol": "async runtime",
    "actix-rt": "async runtime",
    # HTTP clients and servers.
    "reqwest": "HTTP",
    "hyper": "HTTP",
    "ureq": "HTTP",
    "isahc": "HTTP",
    "surf": "HTTP",
    "attohttpc": "HTTP",
    "curl": "HTTP",
    # OCR and its ONNX Runtime bindings belong to the utilities (toolkit), not capture.
    "ocr": "OCR",
    "ort": "ONNX Runtime",
}


def load_metadata(target):
    out = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return json.loads(out)


def violations(metadata, crates=CAPTURE_CRATES, forbidden=FORBIDDEN):
    """Yields (crate, forbidden name, path of package names) for each forbidden package
    reachable from a listed workspace crate through normal dependency edges."""
    packages = {p["id"]: p for p in metadata["packages"]}
    members = {packages[i]["name"]: i for i in metadata["workspace_members"]}
    graph = {}
    for node in metadata["resolve"]["nodes"]:
        graph[node["id"]] = [
            dep["pkg"]
            for dep in node["deps"]
            if any(kind["kind"] is None for kind in dep["dep_kinds"])
        ]
    for crate in crates:
        if crate not in members:
            raise SystemExit(f"{crate} is not a workspace member; update the rule list")
        root = members[crate]
        parent = {root: None}
        queue = deque([root])
        found = {}
        while queue:
            current = queue.popleft()
            name = packages[current]["name"]
            if name in forbidden and name not in found:
                path, step = [], current
                while step is not None:
                    path.append(packages[step]["name"])
                    step = parent[step]
                found[name] = list(reversed(path))
            for dep in graph.get(current, []):
                if dep not in parent:
                    parent[dep] = current
                    queue.append(dep)
        for name, path in sorted(found.items()):
            yield crate, name, path


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--metadata",
        action="append",
        help="read `cargo metadata` JSON from this file instead of running cargo (repeatable)",
    )
    args = parser.parse_args()
    if args.metadata:
        resolved = []
        for path in args.metadata:
            with open(path, encoding="utf-8") as f:
                resolved.append((path, json.load(f)))
    else:
        resolved = [(target, load_metadata(target)) for target in TARGETS]
    crates = CAPTURE_CRATES + sorted(EXCLUDED)
    paths = {}
    for target, metadata in resolved:
        for crate, name, path in violations(metadata, crates):
            paths.setdefault((crate, name, " -> ".join(path)), []).append(target)
    failures = 0
    for (crate, name, chain), targets in sorted(paths.items()):
        allowed = name in EXCLUDED.get(crate, ())
        failures += not allowed
        print(
            f"{'excluded' if allowed else 'error'}: {crate} reaches {name} ({FORBIDDEN[name]})"
            f" on {', '.join(targets)}: {chain}"
        )
    if failures:
        print(
            f"{failures} forbidden dependency path(s). See 'Dependency rules' in docs/DEVELOPMENT.md.",
            file=sys.stderr,
        )
        return 1
    print(f"Dependency rules hold for {len(CAPTURE_CRATES)} capture-path crates ({len(EXCLUDED)} excluded).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
