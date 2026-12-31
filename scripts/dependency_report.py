#!/usr/bin/env python3
"""Report active multi-version dependencies for both independent Cargo graphs."""

from __future__ import annotations

import json
import subprocess
import sys
from collections import defaultdict, deque
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"

# Accepted active multi-version families, recorded separately for each lockfile.
# CI fails only when a family gains an unreviewed version or a new family appears.
BASELINES: dict[str, dict[str, set[str]]] = {
    "root workspace": {
        "fontdb": {"0.23.0", "0.24.0"},
        "font-types": {"0.11.3", "0.12.7"},
        "harfrust": {"0.5.2", "0.16.2"},
        "hashbrown": {"0.16.1", "0.17.1"},
        "miniz_oxide": {"0.8.9", "0.9.1"},
        "nom": {"7.1.3", "8.0.0"},
        "read-fonts": {"0.37.0", "0.41.0", "0.47.0"},
        "roxmltree": {"0.20.0", "0.21.1"},
        "rustc-hash": {"1.1.0", "2.1.3"},
        "shlex": {"1.3.0", "2.0.1"},
        "skrifa": {"0.40.0", "0.44.0", "0.50.0"},
        "syn": {"2.0.117", "3.0.3"},
        "unicode-width": {"0.1.14", "0.2.3"},
        "zocket": {"0.2.3", "0.3.0"},
    },
    "standalone wgpu-api": {
        "font-types": {"0.11.3", "0.12.7"},
        "hashbrown": {"0.16.1", "0.17.1"},
        "read-fonts": {"0.37.0", "0.41.0"},
        "rustc-hash": {"1.1.0", "2.1.3"},
        "skrifa": {"0.40.0", "0.44.0"},
        "syn": {"2.0.119", "3.0.10"},
        "unicode-width": {"0.1.14", "0.2.3"},
    },
}


def duplicate_versions(metadata: dict[str, Any]) -> dict[str, set[str]]:
    """Return active package names that resolve to more than one version."""
    packages = {package["id"]: package for package in metadata["packages"]}
    versions: dict[str, set[str]] = defaultdict(set)
    for node in metadata["resolve"]["nodes"]:
        package = packages[node["id"]]
        versions[package["name"]].add(package["version"])
    return {name: found for name, found in versions.items() if len(found) > 1}


def _optional_dependency_is_enabled(
    package: dict[str, Any], node: dict[str, Any], dependency: dict[str, Any]
) -> bool:
    alias = dependency.get("rename") or dependency["name"]
    enabled_features = set(node.get("features", []))
    if alias in enabled_features:
        return True
    return any(
        feature in enabled_features
        and any(
            value == f"dep:{alias}" or value.startswith(f"{alias}/")
            for value in package.get("features", {}).get(feature, [])
        )
        for feature in package.get("features", {})
    )


def _split_cfg_args(expression: str) -> list[str]:
    parts = []
    depth = 0
    quoted = False
    escaped = False
    start = 0
    for index, character in enumerate(expression):
        if escaped:
            escaped = False
        elif character == "\\" and quoted:
            escaped = True
        elif character == '"':
            quoted = not quoted
        elif not quoted and character == "(":
            depth += 1
        elif not quoted and character == ")":
            depth -= 1
        elif not quoted and depth == 0 and character == ",":
            parts.append(expression[start:index].strip())
            start = index + 1
    tail = expression[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _cfg_matches(expression: str, cfgs: set[str]) -> bool:
    expression = expression.strip()
    for operator in ("all", "any", "not"):
        prefix = f"{operator}("
        if expression.startswith(prefix) and expression.endswith(")"):
            arguments = _split_cfg_args(expression[len(prefix) : -1])
            if operator == "all":
                return all(_cfg_matches(argument, cfgs) for argument in arguments)
            if operator == "any":
                return any(_cfg_matches(argument, cfgs) for argument in arguments)
            return len(arguments) == 1 and not _cfg_matches(arguments[0], cfgs)
    if "=" in expression:
        key, value = expression.split("=", 1)
        return f"{key.strip()}={value.strip()}" in cfgs
    return expression in cfgs


def _target_applies(target: str | None, platform: str, cfgs: set[str]) -> bool:
    if target is None:
        return True
    target = target.strip()
    if target == platform:
        return True
    if target.startswith("cfg(") and target.endswith(")"):
        return _cfg_matches(target[4:-1], cfgs)
    return False


def _active_scopes(
    package: dict[str, Any],
    node: dict[str, Any],
    edge: dict[str, Any],
    is_workspace_member: bool,
    platform: str,
    cfgs: set[str],
) -> set[str]:
    scopes = set()
    for kind in edge["dep_kinds"]:
        if not _target_applies(kind.get("target"), platform, cfgs):
            continue
        if kind["kind"] == "dev" and not is_workspace_member:
            continue
        declarations = [
            dependency
            for dependency in package.get("dependencies", [])
            if edge["name"] in {dependency["name"], dependency.get("rename")}
            and dependency.get("kind") == kind["kind"]
            and dependency.get("target") == kind.get("target")
        ]
        if declarations and all(dependency.get("optional", False) for dependency in declarations):
            if not any(
                _optional_dependency_is_enabled(package, node, dependency)
                for dependency in declarations
            ):
                continue
        scope = kind["kind"] or "normal"
        if declarations and any(dependency.get("optional", False) for dependency in declarations):
            scope += ", optional"
        if kind.get("target"):
            scope += f", {kind['target']}"
        scopes.add(scope)
    return scopes


def active_graph(
    metadata: dict[str, Any], platform: str = TARGET, cfgs: set[str] | None = None
) -> tuple[set[str], dict[str, set[tuple[str, str]]]]:
    """Walk enabled dependencies from workspace roots, ignoring inactive optional edges."""
    if cfgs is None:
        cfg_output = subprocess.run(
            ["rustc", "--print", "cfg", "--target", platform],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        cfgs = set(cfg_output.splitlines())
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    workspace_members = set(metadata["workspace_members"])
    active = workspace_members & nodes.keys()
    incoming: dict[str, set[tuple[str, str]]] = defaultdict(set)
    queue = deque(active)
    while queue:
        parent_id = queue.popleft()
        parent = packages[parent_id]
        node = nodes[parent_id]
        for edge in node["deps"]:
            target_id = edge["pkg"]
            if target_id not in nodes:
                continue
            scopes = _active_scopes(
                parent, node, edge, parent_id in workspace_members, platform, cfgs
            )
            if not scopes:
                continue
            for scope in scopes:
                incoming[target_id].add((parent_id, scope))
            if target_id not in active:
                active.add(target_id)
                queue.append(target_id)
    return active, incoming


def baseline_violations(
    found: dict[str, set[str]], baseline: dict[str, set[str]]
) -> dict[str, set[str]]:
    """Return duplicate families or versions that are absent from the baseline."""
    return {
        name: versions - baseline.get(name, set())
        for name, versions in found.items()
        if versions - baseline.get(name, set())
    }


def report_graph(label: str, manifest: Path) -> bool:
    metadata = json.loads(
        subprocess.run(
            [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--all-features",
                "--filter-platform",
                TARGET,
                "--locked",
                "--manifest-path",
                str(manifest),
            ],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    active, incoming = active_graph(metadata)
    active_metadata = {
        "packages": [packages[package_id] for package_id in active],
        "resolve": {"nodes": [{"id": package_id} for package_id in active]},
    }
    duplicates = duplicate_versions(active_metadata)
    violations = baseline_violations(duplicates, BASELINES[label])
    print(f"\n{label} ({TARGET}, all features; independent Cargo.lock)")
    print(f"  Active resolved packages: {len(active)} / {len(nodes)} resolved nodes")
    print(f"  Multi-version families: {len(duplicates)}")
    if not duplicates:
        print("  No multi-version dependencies.")
    for name in sorted(duplicates):
        print(f"  {name}:")
        for package_id in sorted(
            (node_id for node_id in active if packages[node_id]["name"] == name),
            key=lambda node_id: packages[node_id]["version"],
        ):
            package = packages[package_id]
            parents = sorted(
                f"{packages[parent_id]['name']} {packages[parent_id]['version']} [{scope}]"
                for parent_id, scope in incoming.get(package_id, set())
            )
            origin = "; ".join(parents) if parents else "workspace root"
            print(f"    {package['version']} <- {origin}")

    repeated = []
    for package_id, parents in incoming.items():
        parent_ids = {parent_id for parent_id, _ in parents}
        if len(parent_ids) > 1:
            package = packages[package_id]
            repeated.append((package["name"], package["version"], len(parent_ids)))
    print(
        "  Same-version packages with multiple immediate dependers: "
        f"{len(repeated)} (reported only; not treated as version duplicates)"
    )
    for name, version, count in sorted(repeated)[:8]:
        print(f"    {name} {version}: {count} immediate dependers")

    inactive_names = defaultdict(set)
    for package_id in nodes.keys() - active:
        package = packages[package_id]
        inactive_names[package["name"]].add(package["version"])
    if inactive_names:
        inactive_count = sum(len(versions) for versions in inactive_names.values())
        print(
            "  Lock-resolved nodes outside the active Linux closure: "
            f"{inactive_count} package versions (optional, transitive dev, or other-target branches)"
        )
        if "paste" in inactive_names:
            versions = ", ".join(sorted(inactive_names["paste"]))
            print(
                f"    paste {versions}: inactive optional image AVIF encoder branch; "
                "Cargo audit still scans its lockfile record"
            )

    if violations:
        print("  ERROR: unreviewed duplicate versions exceed the recorded baseline:")
        for name in sorted(violations):
            print(f"    {name}: {', '.join(sorted(violations[name]))}")
        return False
    print("  Baseline: no unreviewed duplicate family or version found.")
    return True


def main() -> int:
    graphs = (
        ("root workspace", ROOT / "Cargo.toml"),
        ("standalone wgpu-api", ROOT / "wgpu-api" / "Cargo.toml"),
    )
    try:
        results = [report_graph(label, manifest) for label, manifest in graphs]
    except subprocess.CalledProcessError as error:
        detail = error.stderr or error.stdout or str(error)
        print(f"Dependency report failed: {detail.strip()}", file=sys.stderr)
        return 2
    except (OSError, KeyError, json.JSONDecodeError) as error:
        print(f"Dependency report failed: {error}", file=sys.stderr)
        return 2
    return 0 if all(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())