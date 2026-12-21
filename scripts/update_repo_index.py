#!/usr/bin/env python3
"""
Fetch live aarch64 release assets + index.toml from Rizky088/BlizzOS,
check upstream latest versions, write docs/packages.json, and optionally
write a markdown summary of available updates for GitHub Issues.
"""
from __future__ import annotations

import json
import os
import re
import tomllib
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPSTREAM_MAP = ROOT / "scripts" / "upstream.json"
OUT_JSON = ROOT / "docs" / "packages.json"
UPDATES_MD = ROOT / ".updates_summary.md"

REPO = os.environ.get("BLIZZOS_REPO", "Rizky088/BlizzOS")
TAG = os.environ.get("BLIZZOS_TAG", "aarch64")
TOKEN = os.environ.get("GITHUB_TOKEN", "")


def http_get(url: str, accept: str | None = None) -> bytes:
    headers = {"User-Agent": "blizzos-repo-updater/1.0"}
    if accept:
        headers["Accept"] = accept
    if TOKEN and "api.github.com" in url:
        headers["Authorization"] = f"Bearer {TOKEN}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=20) as resp:
        return resp.read()


def norm_ver(v: str) -> str:
    v = v.strip().lstrip("vV")
    # Strip Arch pkgrel (-1, -2) if present
    v = re.sub(r"-\d+$", "", v)
    return v


def ver_tuple(v: str) -> tuple:
    parts = re.findall(r"\d+|[a-zA-Z]+", norm_ver(v))
    out = []
    for p in parts:
        out.append((0, int(p)) if p.isdigit() else (1, p.lower()))
    return tuple(out)


def check_upstream(spec: dict) -> tuple[str | None, str | None]:
    kind = spec.get("type")
    try:
        if kind == "github_release":
            repo = spec["repo"]
            raw = http_get(f"https://api.github.com/repos/{repo}/releases/latest", "application/vnd.github+json")
            data = json.loads(raw)
            tag = data.get("tag_name")
            html_url = data.get("html_url") or f"https://github.com/{repo}/releases"
            return (norm_ver(tag) if tag else None), html_url
        if kind == "aur":
            pkg = spec["pkg"]
            raw = http_get(f"https://aur.archlinux.org/rpc/v5/info?arg[]={pkg}")
            data = json.loads(raw)
            res = data.get("results") or []
            if res:
                return norm_ver(res[0].get("Version", "")), f"https://aur.archlinux.org/packages/{pkg}"
    except Exception as e:
        print(f"  [warn] upstream check failed for {spec}: {e}")
    return None, None


def categorize(name: str, desc: str) -> str:
    n = name.lower()
    if n.endswith("-bin") or any(k in n for k in ("steam", "fastfetch", "nautilus")):
        return "apps"
    if any(k in n for k in ("sheng", "braun", "libcamera", "libssc", "libva", "linux-blizzos", "vela")):
        return "hardware"
    return "system"


def main() -> None:
    rel = json.loads(
        http_get(f"https://api.github.com/repos/{REPO}/releases/tags/{TAG}", "application/vnd.github+json")
    )
    assets_by_name = {a["name"]: a for a in rel.get("assets", [])}

    index_asset = assets_by_name.get("index.toml")
    if not index_asset:
        raise SystemExit("index.toml not found in release assets!")

    index_raw = http_get(index_asset["browser_download_url"]).decode("utf-8", errors="replace")
    parsed = tomllib.loads(index_raw)
    upstream_cfg = json.loads(UPSTREAM_MAP.read_text(encoding="utf-8")) if UPSTREAM_MAP.is_file() else {}

    packages = []
    updates = []

    for pkg in parsed.get("packages", []):
        name = pkg["name"]
        version = str(pkg.get("version", ""))
        fname = pkg.get("file", "")
        asset = assets_by_name.get(fname, {})

        upstream_ver = None
        upstream_url = None
        has_update = False

        if name in upstream_cfg:
            upstream_ver, upstream_url = check_upstream(upstream_cfg[name])
            if upstream_ver and ver_tuple(upstream_ver) > ver_tuple(version):
                has_update = True
                updates.append({
                    "name": name,
                    "current": version,
                    "upstream": upstream_ver,
                    "url": upstream_url or "",
                })

        packages.append({
            "name": name,
            "version": version,
            "description": pkg.get("description", ""),
            "file": fname,
            "sha256": pkg.get("sha256", ""),
            "deps": pkg.get("deps", []),
            "size": asset.get("size", 0),
            "downloads": asset.get("download_count", 0),
            "updated_at": asset.get("updated_at", ""),
            "download_url": f"https://repo.blizzos.me/{TAG}/{fname}",
            "category": categorize(name, pkg.get("description", "")),
            "upstream_version": upstream_ver,
            "upstream_url": upstream_url,
            "has_update": has_update,
        })

    packages.sort(key=lambda p: p["name"].lower())

    out = {
        "repo": REPO,
        "arch": TAG,
        "repo_url": f"https://repo.blizzos.me/{TAG}",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "total_packages": len(packages),
        "total_bytes": sum(p["size"] for p in packages),
        "updates_count": len(updates),
        "packages": packages,
    }

    OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {OUT_JSON}: {len(packages)} packages, {len(updates)} update(s) available.")

    if updates:
        lines = [
            f"Upstream updates detected for **{len(updates)}** BlizzOS package(s) (`{TAG}`):\n",
            "| Package | Current | Upstream | Release |",
            "|---|---|---|---|",
        ]
        for u in updates:
            link = f"[Release]({u['url']})" if u["url"] else "-"
            lines.append(f"| `{u['name']}` | `{u['current']}` | **`{u['upstream']}`** | {link} |")
        lines.append("\nRebuild on your VM with `frost build`, run `frost repo-index`, and `gh release upload aarch64 ~/blizzos/repo/* -R Rizky088/BlizzOS --clobber`.")
        UPDATES_MD.write_text("\n".join(lines) + "\n", encoding="utf-8")
    elif UPDATES_MD.exists():
        UPDATES_MD.unlink()


if __name__ == "__main__":
    main()
