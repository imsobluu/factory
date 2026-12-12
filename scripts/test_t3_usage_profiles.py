"""Exercise Nightly settings-to-usage profile discovery without touching real homes."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import t3_usage_profiles as profiles
else:
    import t3_usage_profiles as profiles


def instance(driver, **values):
    return dict(driver=driver, usageAccess="allowed", **values)


class UsageProfileTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        home = patch.object(Path, "home", return_value=self.home)
        home.start()
        self.addCleanup(home.stop)
        self.state = self.home / "userdata"
        self.state.mkdir()
        self.settings = self.state / "settings.json"
        self.codex = ("codex", self.home / ".codex" / "sessions")
        self.claude = ("claude", self.home / ".claude" / "projects")

    def discover(self, roots, **instances):
        self.settings.write_text(json.dumps({"providerInstances": instances}))
        return profiles.discover_profiles(self.state, roots)

    def test_direct_profiles_keep_stable_ids_across_rename_and_scan_order(self):
        second = ("codex", self.home / "extra" / "sessions")
        default = instance("codex", displayName="Coding Pro")
        custom = instance("codex", displayName="Coding Plus", config={"homePath": "~/extra"},
                          environment=[{"name": "CODEX_HOME", "value": "/ignored"}])
        roots = [self.codex, self.claude, second]
        first = self.discover(roots, codex=default, extra=custom, claudeAgent=instance("claudeAgent"))
        self.assertEqual([first[r]["name"] for r in roots], ["Coding Pro", "Claude Code", "Coding Plus"])
        self.assertEqual(len({p["profile_id"] for p in first.values()}), len(roots))
        for item in first.values():
            self.assertRegex(item["profile_id"], r"^[0-9a-f]{64}$")
            self.assertTrue(item["configured"])
            self.assertFalse(item["shared"])
        again = self.discover(roots[::-1], renamed=instance("codex", displayName="New name"))
        self.assertEqual(again[self.codex]["profile_id"], first[self.codex]["profile_id"])
        self.assertNotEqual(again[self.codex]["name"], first[self.codex]["name"])
        self.assertFalse(again[second]["configured"])
        self.assertNotIn(str(self.home), json.dumps(list(first.values())))

    def test_antigravity_uses_exact_managed_folder_and_ignores_legacy_sources(self):
        def managed(key):
            digest = hashlib.sha256(key.encode()).hexdigest()
            return self.state / "providers" / "antigravity" / digest / "antigravity-acp"

        a = ("antigravity", managed("first") / "conversations")
        b = ("antigravity", managed("second"))
        old = ("antigravity", managed("old") / "conversations")
        default = ("antigravity", self.home / ".gemini" / "antigravity-cli" / "conversations")
        result = self.discover([old, default, a, b],
                               first=instance("antigravity", displayName="First"),
                               second=instance("antigravity", displayName="Second"))
        self.assertEqual(result[a]["name"], "First")
        self.assertEqual(result[b]["name"], "Second")
        self.assertFalse(result[old]["configured"])
        self.assertFalse(result[default]["configured"])
        self.assertNotEqual(result[old]["name"], result[default]["name"])

    def test_shared_root_has_no_single_identity_or_label(self):
        self.codex[1].parent.mkdir()
        alias = self.home / "aliased"
        alias.symlink_to(self.codex[1].parent, target_is_directory=True)
        result = self.discover([self.codex],
                               first=instance("codex", displayName="First"),
                               second=instance("codex", config={"homePath": str(alias)}, displayName="Second"))
        value = result[self.codex]
        self.assertTrue(value["shared"])
        self.assertTrue(value["configured"])
        self.assertNotIn(value["name"], {"First", "Second"})
        self.assertIsNone(value["account_id"])
        self.assertIsNone(value["email"])

    def test_explicit_environment_paths_and_sensitive_or_disabled_profiles(self):
        codex = ("codex", self.home / "external" / "sessions")
        claude = ("claude", self.home / "custom" / "projects")
        first = instance("codex", environment=[{"name": "CODEX_HOME", "value": str(codex[1].parent)}])
        second = instance("claudeAgent", environment=[{"name": "CLAUDE_CONFIG_DIR", "value": "~/custom"}])
        result = self.discover([self.codex, self.claude, codex, claude],
                               first=first, second=second, a=instance("codex", enabled=False),
                               b=instance("claudeAgent", config={"enabled": False}))
        self.assertFalse(result[self.codex]["configured"])
        self.assertFalse(result[self.claude]["configured"])
        self.assertTrue(result[codex]["configured"])
        self.assertTrue(result[claude]["configured"])
        first["environment"][0]["sensitive"] = True
        second["usageAccess"] = "denied"
        result = self.discover([self.codex, claude, codex], first=first, second=second)
        self.assertFalse(any(p["configured"] for p in result.values()))

    def test_shadow_login_is_not_a_verified_identity_for_the_shared_home(self):
        for config in ({"setupMode": "managed"}, {"shadowHomePath": "~/shadow"}):
            p = self.discover([self.codex], codex=instance("codex", config=config))[self.codex]
            self.assertTrue(p["configured"])
            self.assertFalse(p["shared"])
            self.assertFalse(p["identity_safe"])

    def test_labels_do_not_forward_paths_addresses_or_opaque_credentials(self):
        for label in ("someone@example.org", "bearer value", "path/to/item", "a" * 54,
                      "Label\nsecret", "~/private", None):
            item = instance("codex", displayName=label, email="person@example.org",
                            accountId="unverified-id", config={"apiKey": "do not forward"})
            p = self.discover([self.codex], codex=item)[self.codex]
            self.assertEqual(p["name"], "Codex")
            self.assertIsNone(p["email"])
            self.assertIsNone(p["account_id"])
            self.assertNotIn("do not forward", str(p))

    def test_missing_settings_yields_an_unconfigured_profile_and_broken_settings_fail_closed(self):
        p = profiles.discover_profiles(self.state, [self.codex])[self.codex]
        self.assertFalse(p["configured"])
        for body in ("[]", "invalid", '{"providerInstances": []}'):
            self.settings.write_text(body)
            with self.assertRaisesRegex(ValueError, "T3 provider settings"):
                profiles.discover_profiles(self.state, [self.codex])
        self.settings.unlink()
        target = self.state / "other"
        target.write_text("{}")
        self.settings.symlink_to(target)
        with self.assertRaisesRegex(ValueError, "T3 provider settings"):
            profiles.discover_profiles(self.state, [self.codex])


if __name__ == "__main__":
    unittest.main()
