import importlib.util
import json
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("publish_nsh_update", ROOT / "scripts/publish-nsh-update.py")
publish = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publish)


def manifest(version, *urls):
    platforms = {f"macos-arch{i}": {"url": url, "sha256": "00", "size": 1} for i, url in enumerate(urls)}
    return json.dumps({"id": "dev.mailstream.Mailstream", "version": version, "platforms": platforms}).encode()


class PublishNshUpdateTests(unittest.TestCase):
    def test_a_manifest_offers_its_own_versions_archive(self):
        name = "Mailstream-NSH-0.1.4210-macos-aarch64.tar.gz"
        self.assertEqual(publish.build_of(manifest("0.1.4210", name)), 4210)
        self.assertEqual(publish.archive_of(manifest("0.1.4210", name)), name)
        for bad in [manifest("1.0.0", name), manifest("0.1.4211", name), manifest("0.1.4210"),
                    manifest("0.1.4210", name, name), manifest("0.1.4210", "https://elsewhere/" + name)]:
            with self.assertRaises(ValueError):
                publish.archive_of(bad)

    def test_only_the_new_and_the_replaced_archive_stay(self):
        new, previous = "Mailstream-NSH-0.1.12-macos-aarch64.tar.gz", "Mailstream-NSH-0.1.9-macos-aarch64.tar.gz"
        # 0.1.11 is an upload whose manifest never went out.
        names = ["latest.json", "latest.json.sig", "appcast-gpui.xml", "Mailstream-GPUI-3.zip", new, previous,
                 "Mailstream-NSH-0.1.11-macos-aarch64.tar.gz", "Mailstream-NSH-0.1.4-macos-aarch64.tar.gz"]
        self.assertEqual(publish.stale_archives(names, {new, previous}), [
            "Mailstream-NSH-0.1.11-macos-aarch64.tar.gz", "Mailstream-NSH-0.1.4-macos-aarch64.tar.gz"])
        self.assertEqual(publish.stale_archives(names[:5], {new, None}), [])


if __name__ == "__main__":
    unittest.main()
