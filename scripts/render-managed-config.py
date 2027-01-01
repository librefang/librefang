"""Render the managed Kustomize overlay from a copy with canonical TOML line endings."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def render(source: Path) -> bytes:
    with tempfile.TemporaryDirectory(prefix="librefang-kustomize-") as temp:
        copy = Path(temp) / "kubernetes"
        shutil.copytree(source / "base", copy / "base")
        relative = Path("overlays/managed-config")
        overlay = copy / relative
        shutil.copytree(source / relative, overlay)
        for path in overlay.rglob("*.toml"):
            data = path.read_bytes()
            if b"\r\n" in data:
                path.write_bytes(data.replace(b"\r\n", b"\n"))
        return subprocess.check_output(["kubectl", "kustomize", str(overlay)])


if __name__ == "__main__":
    root = Path(__file__).resolve().parents[1]
    sys.stdout.buffer.write(render(root / "deploy/kubernetes"))
