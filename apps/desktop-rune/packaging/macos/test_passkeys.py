import unittest

from passkeys import APP_ID, PASSKEYS, TEAM, app_entitlements


class BrowserProfile(unittest.TestCase):
    def test_only_the_approved_app_gets_browser_access(self):
        bundle = {
            "CFBundleIdentifier": "test.browser",
            "CFBundleURLTypes": [{"CFBundleURLSchemes": ["http", "https"]}],
        }
        grants = {APP_ID: "PREFIX.test.browser", TEAM: "ORG", PASSKEYS: True, "extra": True}
        profile = {
            "ApplicationIdentifierPrefix": ["PREFIX"],
            "TeamIdentifier": ["ORG"],
            "Entitlements": grants,
        }
        base = {"existing": True}
        self.assertEqual(
            app_entitlements(bundle, profile, base),
            {"existing": True, APP_ID: "PREFIX.test.browser", TEAM: "ORG", PASSKEYS: True},
        )
        self.assertEqual(base, {"existing": True})
        for wrong in ({APP_ID: "PREFIX.*"}, {TEAM: "OTHER"}, {PASSKEYS: False}):
            with self.assertRaises(ValueError):
                app_entitlements(bundle, {**profile, "Entitlements": {**grants, **wrong}}, base)
        with self.assertRaises(ValueError):
            app_entitlements({**bundle, "CFBundleURLTypes": []}, profile, base)
