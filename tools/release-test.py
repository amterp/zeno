#!/usr/bin/env python3
"""Offline tests for ./release and .github/workflows/release.yml."""

from __future__ import annotations

import hashlib
import os
import stat
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
RELEASE = REPO / "release"
WORKFLOW = REPO / ".github" / "workflows" / "release.yml"
PLIST = (
    '<?xml version="1.0" encoding="UTF-8"?>\n'
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" '
    '"http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
    '<plist version="1.0"><dict>'
    "<key>CFBundleShortVersionString</key><string>0.34.0</string>"
    "</dict></plist>\n"
)


def make_stub(path: Path, body: str) -> None:
    path.write_text(f"#!/bin/bash\nset -euo pipefail\n{body}\n")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def run_prefix(prefix: str, tail: str, cwd: Path, bin_dir: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    script = cwd / "release-harness.rad"
    script.write_text(f"{prefix}\n{tail}\n")
    full_env = {**os.environ, "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}", **env}
    return subprocess.run(["rad", str(script), "patch"], cwd=cwd, env=full_env, text=True, capture_output=True, timeout=60)


def main() -> None:
    release_src = RELEASE.read_text()
    workflow_src = WORKFLOW.read_text()

    checked = subprocess.run(["rad", "check", str(RELEASE)], cwd=REPO, text=True, capture_output=True, timeout=60)
    assert checked.returncode == 0, (checked.stdout, checked.stderr)

    for forbidden in ("homebrew-tap", "update_tap", "brew fetch", "brew update", "amterp/tap/muster", "unzip "):
        assert forbidden not in release_src, f"unexpected {forbidden!r} in release"
    assert 'CASK = "packaging/homebrew/muster.rb"' in release_src
    assert "brew install amterp/tap/muster" not in workflow_src
    assert "./tools/install-release" in workflow_src
    assert workflow_src.count("--json isPrivate -q .isPrivate") >= 2

    prefix = release_src.split('step("preflight")', 1)[0]
    with tempfile.TemporaryDirectory(prefix="muster-release-test-") as tmp:
        root = Path(tmp)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        archive = root / "payload.zip"
        archive.write_bytes(b"stub-zip")
        sha = hashlib.sha256(archive.read_bytes()).hexdigest()

        make_stub(bin_dir / "gh", '''
case "$1 $2" in
  "repo view") echo "${STUB_PRIVATE:-true}" ;;
  "release download") cp "$STUB_ARCHIVE" "$9/$7" ;;
  "release view") printf 'sha256 `%s`\\n' "$STUB_SHA" ;;
  *) exit 1 ;;
esac''')
        make_stub(bin_dir / "ditto", f'''
[[ "$1" == "-x" && "$2" == "-k" ]]
echo ditto >> "$STUB_LOG"
mkdir -p "$4/Muster.app/Contents/MacOS"
cat <<'EOF' > "$4/Muster.app/Contents/Info.plist"
{PLIST}EOF
cat <<'EOF' > "$4/Muster.app/Contents/MacOS/muster-cli"
#!/bin/bash
echo cli >> "$STUB_LOG"
echo "muster 0.34.0"
EOF
chmod +x "$4/Muster.app/Contents/MacOS/muster-cli"''')
        make_stub(bin_dir / "codesign", '''
[[ "$*" == *'identifier "dev.amterp.muster"'* && "$*" == *'CV4835A2BN'* ]]
echo codesign >> "$STUB_LOG"
exit "${STUB_CODESIGN_EXIT:-0}"''')
        make_stub(bin_dir / "xcrun", 'echo stapler >> "$STUB_LOG"')
        make_stub(bin_dir / "spctl", 'echo spctl >> "$STUB_LOG"; echo "source=Notarized Developer ID"')

        # Private-repo guard: allows private, rejects public.
        assert run_prefix(prefix, "require_private_repo()", root, bin_dir, {"STUB_PRIVATE": "true"}).returncode == 0
        pub = run_prefix(prefix, "require_private_repo()", root, bin_dir, {"STUB_PRIVATE": "false"})
        assert pub.returncode != 0 and "not private" in pub.stderr

        # Signature failure must stop before executing muster-cli.
        fail_dir = root / "fail"
        (fail_dir / "work").mkdir(parents=True)
        fail_log = fail_dir / "order.log"
        bad = run_prefix(prefix, 'verify_artifact("0.34.0", "work")', fail_dir, bin_dir, {
            "STUB_ARCHIVE": str(archive), "STUB_SHA": sha, "STUB_LOG": str(fail_log), "STUB_CODESIGN_EXIT": "1",
        })
        assert bad.returncode != 0
        assert fail_log.read_text().splitlines() == ["ditto", "codesign"]

        # Happy path: verifies signature, stapler, and Gatekeeper before running muster-cli.
        ok_dir = root / "ok"
        (ok_dir / "work").mkdir(parents=True)
        ok_log = ok_dir / "order.log"
        ok = run_prefix(prefix, 'print("SHA=" + verify_artifact("0.34.0", "work"))', ok_dir, bin_dir, {
            "STUB_ARCHIVE": str(archive), "STUB_SHA": sha, "STUB_LOG": str(ok_log),
        })
        assert ok.returncode == 0 and f"SHA={sha}" in ok.stdout, (ok.stdout, ok.stderr)
        assert ok_log.read_text().splitlines() == ["ditto", "codesign", "stapler", "spctl", "cli"]

    print("release: private-repo guard, signature-first verification, and local cask tracking pass")


if __name__ == "__main__":
    main()
