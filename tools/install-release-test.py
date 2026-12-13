"""Drive the installer and install-main against scratch applications and an offline release."""

import hashlib
import os
import plistlib
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
CLI = "Contents/MacOS/muster-cli"
DAEMON = "Contents/Library/MusterDaemon.app/Contents/MacOS/muster-daemon"


def executable(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/bash\nset -eu\n" + body + "\n")
    path.chmod(0o755)


def make_app(app, version):
    executable(app / CLI, f"""
if [[ $1 == --version ]]; then
    echo ran >> "$HOME/cli"
    echo "muster {version}"
else
    printf '%s\\n' "$SHELL" "${{MUSTER_HOME:-}}" > "$HOME/checked-env"
    echo '{{"daemons":[]}}'
fi""")
    executable(app / DAEMON, f'echo "muster-daemon {version} (release)"')
    with (app / "Contents/Info.plist").open("wb") as plist:
        plistlib.dump({"CFBundleShortVersionString": version}, plist)


class Release(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="install release ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.app = self.root / "Applications/Muster.app"
        self.app.parent.mkdir()
        self.installer = self.root / "install-release"
        # Redirect just the install destination. No test can target the Mac's own app.
        script = (TOOLS / "install-release").read_text()
        self.assertEqual(script.count("/Applications/Muster.app"), 1)
        self.installer.write_text(script.replace("/Applications/Muster.app", f'"{self.app}"'))
        self.installer.chmod(0o755)
        shutil.copy(TOOLS / "install-main", self.root)
        self.bin = self.root / "bin"
        executable(self.bin / "uname", "echo 'Darwin arm64'")
        executable(self.bin / "sw_vers", "echo 26.4")
        executable(self.bin / "codesign", """
[[ "$*" == *dev.amterp.muster* && "$*" == *CV4835A2BN* && $FAIL != signature ]]""")
        executable(self.bin / "spctl", """
[[ $FAIL != notarization ]] || exit 1
echo 'source=Notarized Developer ID' >&2""")
        executable(self.bin / "pgrep", "exit 1")
        executable(self.bin / "muster", "exit 1")
        executable(self.bin / "gh", """
[[ "$*" == *github.com/amterp/muster* ]] || exit 2
case "$2" in
  view)
    [[ $FAIL != auth ]] || exit 1
    printf 'v2.0.0\\tsha256:%s\\n' "$DIGEST" ;;
  download)
    [[ $3 == v2.0.0 && "$*" == *Muster-2.0.0-arm64.zip* ]] || exit 2
    touch "$HOME/download"
    cp "$HOME/asset.zip" "${!#}/Muster-2.0.0-arm64.zip" ;;
  *) exit 2 ;;
esac""")
        self.archive = self.root / "asset.zip"
        source = self.root / "Muster.app"
        make_app(source, "2.0.0")
        with zipfile.ZipFile(self.archive, "w") as asset:
            for file in source.rglob("*"):
                if file.is_file():
                    asset.write(file, file.relative_to(self.root))

    def install(self, *args, fail="", ok=True):
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        env = dict(HOME=str(self.root), TMPDIR=str(self.root), SHELL="/bin/zsh",
                   MUSTER_DAEMON_SOCKET=str(self.root / "custom/daemon/release.sock"),
                   PATH=f"{self.bin}:{os.environ['PATH']}", FAIL=fail,
                   DIGEST="0" * 64 if fail == "checksum" else digest)
        run = subprocess.run([self.installer, *args], env=env, cwd=self.root,
                             text=True, capture_output=True, stdin=subprocess.DEVNULL, timeout=30)
        self.assertEqual(run.returncode == 0, ok, run.stdout + run.stderr)
        self.assertFalse(list(self.root.glob("muster-release.*")))
        return run.stdout + run.stderr

    def test_first_install_and_no_downgrade(self):
        self.install("--dry-run")
        self.assertFalse(self.app.exists())
        self.install(ok=False)
        self.assertFalse(self.app.exists())
        self.install("--yes")
        self.assertTrue((self.app / CLI).is_file())
        (self.root / "download").unlink()
        self.install("--yes")
        make_app(self.app, "2.0.1-dev")
        self.install("--yes")
        self.assertFalse((self.root / "download").exists())

    def test_upgrade_keeps_previous_bundle(self):
        make_app(self.app, "1.9.9")
        self.install("--yes")
        self.assertEqual((self.root / "checked-env").read_text().splitlines(),
                         ["/bin/zsh", str(self.root / "custom")])
        self.assertIn("2.0.0", (self.app / CLI).read_text())
        self.assertIn("1.9.9", (self.app.with_suffix(".app.1.9.9") / CLI).read_text())

    def test_failed_checks_do_not_run_the_download(self):
        for fail in ("auth", "checksum", "signature", "notarization"):
            with self.subTest(fail=fail):
                self.install("--yes", fail=fail, ok=False)
                self.assertFalse((self.root / "cli").exists())
                self.assertFalse(self.app.exists())


if __name__ == "__main__":
    unittest.main()
