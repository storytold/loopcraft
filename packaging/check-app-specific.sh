#!/usr/bin/env bash
# App-specific package assertions retained alongside shared packaging lint.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

bash packaging/linux/apprun-test.sh
bash packaging/linux/nightly-arch-tar-test.sh

python3 - <<'PYEOF'
import yaml
manifests = []
for name in ("ai.storyteller.loopcraft.yml", "ai.storyteller.loopcraft.bundle.yml"):
    with open("packaging/linux/flatpak/" + name) as source:
        manifest = yaml.safe_load(source)
    assert manifest["id"] == "ai.storyteller.loopcraft" and manifest["command"] == "loopcraft", name
    manifests.append(manifest)
for key in ("runtime", "runtime-version", "sdk", "finish-args"):
    assert manifests[0][key] == manifests[1][key], f"Flatpak manifests disagree on {key}"
print("LoopCraft package identity ok")
PYEOF
