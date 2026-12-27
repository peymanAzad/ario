#!/usr/bin/env python3
"""Exercise the actual WinGet release bundle on a clean Windows Actions runner."""

import argparse
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import threading
from contextlib import contextmanager
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from smoke_daemon import check_daemon


def winget(*args):
    print("winget", *args, flush=True)
    subprocess.run(["winget", *args], check=True, timeout=240)


@contextmanager
def local_installer(archive, manifest):
    # The GitHub release URL doesn't exist yet. Serve only the build artifact,
    # leaving its hash, aliases and dependency declarations intact.
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        public = root / "public"
        public.mkdir()
        shutil.copyfile(archive, public / archive.name)
        local = shutil.copytree(manifest, root / "manifest")
        (installer,) = local.glob("*.installer.yaml")
        handler = partial(SimpleHTTPRequestHandler, directory=str(public))
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            url = f"http://127.0.0.1:{server.server_port}/{archive.name}"
            content, count = re.subn(
                r'(?m)^    InstallerUrl: "https://[^"]+"$',
                f'    InstallerUrl: "{url}"',
                installer.read_text(encoding="utf-8"),
            )
            if count != 1:
                raise ValueError("expected one release installer URL")
            installer.write_text(content, encoding="utf-8")
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                yield local
            finally:
                server.shutdown()
                thread.join()


def refresh_path():
    # WinGet updates the persistent PATH, not the environment of this process.
    import winreg

    for hive, key in (
        (
            winreg.HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (winreg.HKEY_CURRENT_USER, "Environment"),
    ):
        with winreg.OpenKey(hive, key) as env:
            try:
                value, _ = winreg.QueryValueEx(env, "Path")
            except FileNotFoundError:
                continue
            os.environ["PATH"] += os.pathsep + winreg.ExpandEnvironmentStrings(value)


def check_install(manifest, version):
    for command in ("ario", "ario_daemon", "aria2c"):
        if shutil.which(command):
            raise RuntimeError(f"{command} is already installed. Use a clean runner.")
    options = (
        "--manifest",
        str(manifest),
        "--silent",
        "--disable-interactivity",
        "--accept-source-agreements",
    )
    winget("install", *options, "--accept-package-agreements", "--dependency-source", "winget")
    try:
        refresh_path()
        winget(
            "list",
            "--id",
            "aria2.aria2",
            "--exact",
            "--source",
            "winget",
            "--accept-source-agreements",
            "--disable-interactivity",
        )
        subprocess.run(["aria2c", "--version"], check=True, timeout=10)
        for command in ("ario", "ario_daemon"):
            output = subprocess.check_output([command, "--version"], text=True, timeout=10).strip()
            if output != f"{command} {version}":
                raise RuntimeError(f"expected {command} {version}, got {output!r}")
            print(output, flush=True)
        check_daemon(shutil.which("ario_daemon"))
    finally:
        winget("uninstall", *options)
    for command in ("ario", "ario_daemon"):
        if shutil.which(command):
            raise RuntimeError(f"{command} remains on PATH after uninstall")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--manifests", required=True, type=Path)
    parser.add_argument("--package-id", required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    if os.name != "nt" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        parser.error("this test installs packages on a disposable GitHub-hosted Windows runner")

    with tempfile.TemporaryDirectory() as tmp:
        with tarfile.open(args.manifests) as bundle:
            bundle.extractall(tmp, filter="data")
        manifest = Path(
            tmp, "manifests", args.package_id[0].lower(), *args.package_id.split("."), args.version
        )
        winget("settings", "--enable", "LocalManifestFiles")
        try:
            winget("validate", "--manifest", str(manifest))
            with local_installer(args.archive, manifest) as local:
                check_install(local, args.version)
        finally:
            winget("settings", "--disable", "LocalManifestFiles")


if __name__ == "__main__":
    main()
