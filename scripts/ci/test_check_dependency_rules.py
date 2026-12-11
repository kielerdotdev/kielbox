"""Unit tests for check-dependency-rules.py: python3 scripts/ci/test_check_dependency_rules.py"""
import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "rules", pathlib.Path(__file__).with_name("check-dependency-rules.py")
)
rules = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rules)


def metadata(edges):
    """edges: {package: [(dependency, kind)]}; kind None is a normal edge."""
    names = {"capture", "app"} | set(edges) | {dep for deps in edges.values() for dep, _ in deps}
    return {
        "packages": [{"id": n, "name": n} for n in sorted(names)],
        "workspace_members": ["capture", "app"],
        "resolve": {
            "nodes": [
                {
                    "id": n,
                    "deps": [
                        {"pkg": dep, "dep_kinds": [{"kind": kind}]} for dep, kind in edges.get(n, [])
                    ],
                }
                for n in sorted(names)
            ]
        },
    }


class Rules(unittest.TestCase):
    def test_transitive_normal_edges_are_reported_with_their_path(self):
        found = list(
            rules.violations(
                metadata({"capture": [("helper", None)], "helper": [("tokio", None)]}),
                ["capture"],
            )
        )
        self.assertEqual(found, [("capture", "tokio", ["capture", "helper", "tokio"])])

    def test_dev_and_build_edges_are_ignored(self):
        found = list(
            rules.violations(
                metadata({"capture": [("tokio", "dev"), ("reqwest", "build")]}), ["capture"]
            )
        )
        self.assertEqual(found, [])

    def test_unlisted_crates_are_not_checked(self):
        found = list(rules.violations(metadata({"app": [("rune", None)]}), ["capture"]))
        self.assertEqual(found, [])

    def test_unknown_crate_names_fail_loudly(self):
        with self.assertRaises(SystemExit):
            list(rules.violations(metadata({}), ["renamed-crate"]))


if __name__ == "__main__":
    unittest.main()
