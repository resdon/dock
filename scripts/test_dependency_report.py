import unittest

from dependency_report import (
    TARGET,
    _target_applies,
    active_graph,
    baseline_violations,
    duplicate_versions,
)


class DependencyReportTests(unittest.TestCase):
    def test_only_active_multi_version_packages_are_reported(self):
        metadata = {
            "packages": [
                {"id": "root", "name": "root", "version": "1.0.0"},
                {"id": "one", "name": "shared", "version": "1.0.0"},
                {"id": "two", "name": "shared", "version": "2.0.0"},
                {"id": "one-again", "name": "single", "version": "1.0.0"},
            ],
            "resolve": {
                "nodes": [
                    {"id": "root"},
                    {"id": "one"},
                    {"id": "two"},
                    {"id": "one-again"},
                ]
            },
        }

        self.assertEqual(duplicate_versions(metadata), {"shared": {"1.0.0", "2.0.0"}})

    def test_baseline_rejects_new_families_and_versions(self):
        found = {
            "known": {"1.0.0", "2.0.0", "3.0.0"},
            "new": {"0.1.0", "0.2.0"},
        }
        baseline = {"known": {"1.0.0", "2.0.0"}}

        self.assertEqual(
            baseline_violations(found, baseline),
            {"known": {"3.0.0"}, "new": {"0.1.0", "0.2.0"}},
        )

    def test_inactive_optional_branch_is_not_counted_as_active(self):
        metadata = {
            "workspace_members": ["root"],
            "packages": [
                {
                    "id": "root",
                    "name": "root",
                    "version": "1.0.0",
                    "dependencies": [
                        {"name": "image", "kind": None, "target": None, "optional": False}
                    ],
                    "features": {},
                },
                {
                    "id": "image",
                    "name": "image",
                    "version": "1.0.0",
                    "dependencies": [
                        {"name": "ravif", "kind": None, "target": None, "optional": True}
                    ],
                    "features": {"avif": ["dep:ravif"], "png": []},
                },
                {
                    "id": "ravif",
                    "name": "ravif",
                    "version": "1.0.0",
                    "dependencies": [
                        {"name": "paste", "kind": None, "target": None, "optional": False}
                    ],
                    "features": {},
                },
                {"id": "paste", "name": "paste", "version": "1.0.0", "dependencies": []},
            ],
            "resolve": {
                "nodes": [
                    {
                        "id": "root",
                        "features": [],
                        "deps": [
                            {
                                "name": "image",
                                "pkg": "image",
                                "dep_kinds": [{"kind": None, "target": None}],
                            }
                        ],
                    },
                    {
                        "id": "image",
                        "features": ["png"],
                        "deps": [
                            {
                                "name": "ravif",
                                "pkg": "ravif",
                                "dep_kinds": [{"kind": None, "target": None}],
                            }
                        ],
                    },
                    {
                        "id": "ravif",
                        "features": [],
                        "deps": [
                            {
                                "name": "paste",
                                "pkg": "paste",
                                "dep_kinds": [{"kind": None, "target": None}],
                            }
                        ],
                    },
                    {"id": "paste", "features": [], "deps": []},
                ]
            },
        }

        active, _ = active_graph(metadata, cfgs={"unix"})

        self.assertEqual(active, {"root", "image"})

    def test_target_cfgs_are_filtered_for_linux(self):
        linux_cfgs = {"unix", 'target_arch="x86_64"', 'target_os="linux"'}

        self.assertTrue(
            _target_applies('cfg(all(unix, target_os = "linux"))', TARGET, linux_cfgs)
        )
        self.assertFalse(
            _target_applies('cfg(target_arch = "wasm32")', TARGET, linux_cfgs)
        )


if __name__ == "__main__":
    unittest.main()