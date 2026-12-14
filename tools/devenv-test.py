#!/usr/bin/env python3
"""Check which Docker config the devenv uses to build its public image."""

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DOCKER = """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

match sys.argv[1:]:
    case ["context", "show"]:
        print("desktop-linux")
    case ["info", "--format", _]:
        config = Path.home() / ".docker"
        extra = json.loads((config / "config.json").read_text()).get("cliPluginsExtraDirs", [])
        for directory in [config / "cli-plugins", *map(Path, extra)]:
            buildx = directory / "docker-buildx"
            if buildx.is_file():
                print(buildx)
                break
    case ["build", *_]:
        config = Path(os.environ.get("DOCKER_CONFIG", Path.home() / ".docker"))
        files = config / "config.json"
        result = {
            "directory": str(config),
            "config": json.loads(files.read_text()) if files.exists() else None,
            "buildx": str((config / "cli-plugins" / "docker-buildx").resolve()),
            "context": (config / "contexts" / "fixture").is_file(),
            "host": os.environ.get("DOCKER_HOST"),
        }
        Path(os.environ["BUILD_OBSERVED"]).write_text(json.dumps(result))
"""


def main():
    with tempfile.TemporaryDirectory(prefix="muster-devenv-test-") as directory:
        root = Path(directory)
        devenv = root / "checkout" / "devenv"
        (devenv / ".ssh").mkdir(parents=True)
        (devenv / ".ssh" / "id_ed25519").touch()
        (devenv / ".ssh" / "id_ed25519.pub").write_text("fixture key\n")
        driver = devenv / "devenv"
        shutil.copy2(REPO / "devenv" / "devenv", driver)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        docker = bin_dir / "docker"
        docker.write_text(DOCKER)
        docker.chmod(0o755)
        ssh = bin_dir / "ssh"
        ssh.symlink_to(shutil.which("true"))
        home = root / "home"
        config_dir = home / ".docker"
        (config_dir / "contexts").mkdir(parents=True)
        (config_dir / "contexts" / "fixture").touch()
        (config_dir / "cli-plugins").mkdir()
        buildx = config_dir / "cli-plugins" / "docker-buildx"
        buildx.touch()
        buildx.chmod(0o755)
        config_path = config_dir / "config.json"
        credentials = {"currentContext": "desktop-linux", "credsStore": "desktop"}
        config_path.write_text(json.dumps(credentials))
        observed = root / "build.json"
        env = {key: value for key, value in os.environ.items() if not key.startswith("DOCKER_")}
        env.update(HOME=str(home), PATH=f"{bin_dir}:{os.environ['PATH']}", BUILD_OBSERVED=str(observed))

        def run(command="up", **overrides):
            subprocess.run(
                [driver, command], env={**env, **overrides}, check=True, capture_output=True,
                timeout=20,
            )
            return json.loads(observed.read_text())

        isolated = run()
        assert isolated["directory"] != str(config_dir), isolated
        assert isolated["config"] == {
            "currentContext": "desktop-linux",
            "auths": {"https://index.docker.io/v1/": {}},
        }, isolated
        assert isolated["buildx"] == str((config_dir / "cli-plugins/docker-buildx").resolve()), isolated
        assert isolated["context"], isolated
        assert not (devenv.parent / "target").exists()
        assert json.loads(config_path.read_text()) == credentials

        extra = home / "plugins"
        extra.mkdir()
        (config_dir / "cli-plugins/docker-buildx").rename(extra / "docker-buildx")
        credentials["cliPluginsExtraDirs"] = [str(extra)]
        config_path.write_text(json.dumps(credentials))
        isolated = run()
        assert isolated["buildx"] == str((extra / "docker-buildx").resolve()), isolated
        assert json.loads(config_path.read_text()) == credentials

        assert run("build")["config"] == credentials
        assert run(DOCKER_CONFIG=str(config_dir))["config"] == credentials
        host = "unix:///other-engine.sock"
        with_host = run(DOCKER_HOST=host)
        assert with_host["config"] == credentials and with_host["host"] == host, with_host
        config_path.unlink()
        assert run()["directory"] == str(config_dir)

    print("devenv: public fixture build keeps Docker's context and plugins without its credentials")


if __name__ == "__main__":
    main()
