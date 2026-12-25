"""scripts/update-manifest.py builds the updater's latest.json."""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("update_manifest", Path(__file__).parents[2] / "scripts/update-manifest.py")
um = importlib.util.module_from_spec(spec)
spec.loader.exec_module(um)


class UpdateManifestTest(unittest.TestCase):
    def test_fragments_merge_into_one_manifest_per_platform(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            (d / "a.sig").write_text("SIG-A\n")
            (d / "b.sig").write_text("SIG-B")
            frags = []
            for target, file, sig in [("darwin-aarch64", "t.app.tar.gz", "a.sig"),
                                      ("windows-x86_64-nvidia", "t-setup.exe", "b.sig")]:
                p = d / f"{target}.json"
                p.write_text(json.dumps(um.fragment(target, file, str(d / sig))))
                frags.append(str(p))
            m = um.merge("v0.2.1", "https://example.com/dl/v0.2.1/", frags)
        self.assertEqual(m["version"], "0.2.1")
        self.assertEqual(m["platforms"]["darwin-aarch64"],
                         {"url": "https://example.com/dl/v0.2.1/t.app.tar.gz", "signature": "SIG-A"})
        self.assertEqual(m["platforms"]["windows-x86_64-nvidia"]["signature"], "SIG-B")

    def test_no_fragments_is_an_error_not_an_empty_update(self):
        with self.assertRaises(SystemExit):
            um.merge("v0.2.1", "https://example.com", [])


if __name__ == "__main__":
    unittest.main()
