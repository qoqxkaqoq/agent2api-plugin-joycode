#!/usr/bin/env python3
"""编译并打包 Agent2API JoyCode WASM 插件。

用法：
  python pack.py                      # 编译 release wasm 并生成 dist/*.zip 与 .sha256
  python pack.py --skip-build         # 跳过 cargo，直接用已编译的 wasm 打包
  python pack.py --sdk-path <路径>    # 指定本地 agent2api-wasm-sdk 目录（用于离线/本地调试）

产物为官方规范命名的 <pack.id>-<pack.version>-wasm32-unknown-unknown.zip，
且 pack.json、wasm.json、joycode.wasm 位于 ZIP 根目录（不多套一层目录）。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--sdk-path", help="本地 agent2api-wasm-sdk 目录（覆盖 git 依赖）")
    args = parser.parse_args()

    pack = json.loads((ROOT / "pack.json").read_text(encoding="utf-8"))
    entry_name = pack["entry"]["wasm32-unknown-unknown"]
    crate_name = "agent2api_wasm_joycode"  # Cargo.toml package: agent2api-wasm-joycode

    if not args.skip_build:
        cmd = ["cargo", "build", "--release", "--target", "wasm32-unknown-unknown"]
        if args.sdk_path:
            sdk_path = Path(args.sdk_path).resolve().as_posix()
            cmd += [
                "--config",
                f'patch."https://github.com/ProvidersPlugin/Agent2Providers.git".agent2api-wasm-sdk.path="{sdk_path}"',
            ]
        print("Running:", " ".join(cmd))
        subprocess.run(cmd, cwd=ROOT, check=True)

    wasm_src = ROOT / "target" / "wasm32-unknown-unknown" / "release" / f"{crate_name}.wasm"
    if not wasm_src.is_file():
        print(f"找不到编译产物：{wasm_src}", file=sys.stderr)
        return 1
    if wasm_src.stat().st_size > 16 * 1024 * 1024:
        print("WASM 文件超过 16 MiB 上限", file=sys.stderr)
        return 1

    dist = ROOT / "dist"
    dist.mkdir(exist_ok=True)
    staging = dist / "staging"
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True)

    shutil.copy2(ROOT / "pack.json", staging / "pack.json")
    shutil.copy2(ROOT / "wasm.json", staging / "wasm.json")
    shutil.copy2(wasm_src, staging / entry_name)

    assets = ROOT / pack.get("icons", "assets")
    if assets.is_dir():
        shutil.copytree(assets, staging / pack.get("icons", "assets"))

    zip_name = f"{pack['id']}-{pack['version']}-wasm32-unknown-unknown.zip"
    zip_path = dist / zip_name
    if zip_path.exists():
        zip_path.unlink()
    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for path in sorted(staging.rglob("*")):
            if path.is_file():
                zf.write(path, path.relative_to(staging).as_posix())
    shutil.rmtree(staging)

    if zip_path.stat().st_size > 24 * 1024 * 1024:
        print("ZIP 超过 24 MiB 上限", file=sys.stderr)
        return 1

    sha256 = hashlib.sha256(zip_path.read_bytes()).hexdigest()
    sha_path = Path(str(zip_path) + ".sha256")
    sha_path.write_text(f"{sha256}  {zip_name}\n", encoding="utf-8")

    print(f"打包完成：{zip_path} ({zip_path.stat().st_size / 1024:.1f} KiB)")
    print(f"SHA-256：{sha256}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
