"""Regression tests for the WinGet release bundle and local installation test."""

import hashlib
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
import urllib.request
import zipfile
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import smoke_winget


class ManifestTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / "ario-x86_64-pc-windows-msvc.zip"
        self.bundle = self.root / "ario-winget-manifests.tar.gz"
        self.plan = {
            "announcement_is_prerelease": False,
            "releases": [
                {
                    "app_name": "ario",
                    "app_version": "0.2.4",
                    "hosting": {
                        "github": {
                            "artifact_base_url": "https://github.com",
                            "artifact_download_path": "/peymanAzad/ario/releases/download/v0.2.4",
                        }
                    },
                }
            ],
        }

    def generate(self, paths=("ario.exe", "ario_daemon.exe")):
        with zipfile.ZipFile(self.archive, "w") as archive:
            for path in paths:
                archive.writestr(path, b"test")
        plan = self.root / "plan.json"
        plan.write_text(json.dumps(self.plan), encoding="utf-8")
        return subprocess.run(
            [
                sys.executable,
                SCRIPTS / "winget-manifests.py",
                "--plan",
                plan,
                "--archive",
                self.archive,
                "--output",
                self.bundle,
            ],
            capture_output=True,
            text=True,
            check=False,
        )

    def extract(self):
        with tarfile.open(self.bundle) as bundle:
            bundle.extractall(self.root, filter="data")
        return self.root / "manifests/p/peymanAzad/Ario/0.2.4"

    def test_release_bundle(self):
        result = self.generate(("bin/ario.exe", "bin/ario_daemon.exe"))
        self.assertEqual(result.returncode, 0, result.stderr)
        directory = self.extract()
        expected = {
            "peymanAzad.Ario.yaml": "version",
            "peymanAzad.Ario.installer.yaml": "installer",
            "peymanAzad.Ario.locale.en-US.yaml": "defaultLocale",
        }
        self.assertEqual({p.name for p in directory.iterdir()}, set(expected))
        for filename, kind in expected.items():
            lines = (directory / filename).read_text(encoding="utf-8").splitlines()
            self.assertEqual(
                lines[0],
                "# yaml-language-server: $schema="
                f"https://aka.ms/winget-manifest.{kind}.1.28.0.schema.json",
            )
            self.assertIn(f"ManifestType: {kind}", lines)
            self.assertIn("ManifestVersion: 1.28.0", lines)
            self.assertIn("PackageIdentifier: peymanAzad.Ario", lines)
            self.assertIn('PackageVersion: "0.2.4"', lines)
        installer = (directory / "peymanAzad.Ario.installer.yaml").read_text()
        self.assertIn(
            'InstallerUrl: "https://github.com/peymanAzad/ario/releases/'
            f'download/v0.2.4/{self.archive.name}"',
            installer,
        )
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest().upper()
        self.assertIn(f"InstallerSha256: {digest}", installer)
        self.assertIn("PackageIdentifier: aria2.aria2", installer)
        self.assertIn("NestedInstallerType: portable", installer)
        for alias in ("ario", "ario_daemon"):
            self.assertIn(
                f'RelativeFilePath: "bin/{alias}.exe"\n        PortableCommandAlias: {alias}\n',
                installer,
            )

    def test_rejects_missing_duplicate_or_separated_executables(self):
        for paths in [
            ("ario.exe",),
            ("ario.exe", "other/ario.exe", "ario_daemon.exe"),
            ("ario.exe", "other/ario_daemon.exe"),
        ]:
            with self.subTest(paths=paths):
                self.assertEqual(self.generate(paths).returncode, 2)
                self.assertFalse(self.bundle.exists())

    def test_skips_prereleases(self):
        self.plan["announcement_is_prerelease"] = True
        self.assertIn("only generated for stable releases", self.generate().stderr)
        self.assertFalse(self.bundle.exists())

    def test_local_install_serves_exact_zip_and_preserves_release_bundle(self):
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        directory = self.extract()
        filename = "peymanAzad.Ario.installer.yaml"
        release = (directory / filename).read_text()
        with smoke_winget.local_installer(self.archive, directory) as local:
            installer = (local / filename).read_text()
            url = next(
                json.loads(line.split(": ", 1)[1])
                for line in installer.splitlines()
                if "InstallerUrl:" in line
            )
            self.assertTrue(url.startswith("http://127.0.0.1:"))
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(url, timeout=5) as response:
                self.assertEqual(response.read(), self.archive.read_bytes())
            remote = (
                f"https://github.com/peymanAzad/ario/releases/download/v0.2.4/{self.archive.name}"
            )
            self.assertEqual(installer.replace(url, remote), release)
        self.assertEqual((directory / filename).read_text(), release)
        self.assertFalse(local.exists())

    def test_failed_version_check_still_uninstalls(self):
        with (
            patch.object(smoke_winget, "winget") as winget,
            patch.object(smoke_winget, "refresh_path"),
            patch("shutil.which", return_value=None),
            patch("subprocess.run"),
            patch("subprocess.check_output", return_value="ario 0.1.0"),
            self.assertRaisesRegex(RuntimeError, "expected ario 0.2.4"),
        ):
            smoke_winget.check_install(self.root, "0.2.4")
        self.assertEqual(winget.call_args.args[:3], ("uninstall", "--manifest", str(self.root)))


if __name__ == "__main__":
    unittest.main()
