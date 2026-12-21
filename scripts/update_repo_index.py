#!/usr/bin/env python3
"""
Fetch live aarch64 release assets + index.toml from Rizky088/BlizzOS,
check upstream latest versions in parallel (Arch Official + AUR + GitHub Releases),
write docs/packages.json, and optionally write a markdown summary for GitHub Issues.
"""
from __future__ import annotations

import concurrent.futures
import json
import os
import re
import tomllib
import urllib.error
import urllib.parse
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

INTERNAL_PREFIXES = (
    "blizzos-", "sheng-", "droidloom-", "libcamera-sheng", "libssc",
    "libva-v4l2-iris", "linux-blizzos", "xiaomi-sheng-", "vela-npu",
)
INTERNAL_EXACT = {"glacier", "zero", "braun", "greetd"}


def http_get(url: str, accept: str | None = None) -> bytes:
    headers = {"User-Agent": "blizzos-repo-updater/2.0"}
    if accept:
        headers["Accept"] = accept
    if TOKEN and "api.github.com" in url:
        headers["Authorization"] = f"Bearer {TOKEN}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=15) as resp:
        return resp.read()


def norm_ver(v: str) -> str:
    v = v.strip().lstrip("vV")
    if ":" in v:
        v = v.split(":", 1)[1]
    v = re.sub(r"-\d+$", "", v)
    return v


def ver_tuple(v: str) -> tuple:
    parts = re.findall(r"\d+|[a-zA-Z]+", norm_ver(v))
    return tuple((0, int(p)) if p.isdigit() else (1, p.lower()) for p in parts)


def check_arch_official(pkg: str) -> tuple[str | None, str | None]:
    try:
        q = urllib.parse.quote(pkg)
        raw = http_get(f"https://archlinux.org/packages/search/json/?name={q}")
        data = json.loads(raw)
        res = data.get("results") or []
        if res:
            r = res[0]
            ver = norm_ver(r.get("pkgver", ""))
            repo = r.get("repo", "extra")
            arch = r.get("arch", "x86_64")
            return (ver or None), f"https://archlinux.org/packages/{repo}/{arch}/{pkg}/"
    except Exception:
        pass
    return None, None


def check_aur(pkg: str) -> tuple[str | None, str | None]:
    try:
        q = urllib.parse.quote(pkg)
        raw = http_get(f"https://aur.archlinux.org/rpc/v5/info?arg[]={q}")
        data = json.loads(raw)
        res = data.get("results") or []
        if res:
            ver = norm_ver(res[0].get("Version", ""))
            return (ver or None), f"https://aur.archlinux.org/packages/{pkg}"
    except Exception:
        pass
    return None, None


def check_upstream(name: str, spec: dict | None) -> tuple[str | None, str | None, str]:
    """Returns (upstream_version, upstream_url, source_type)."""
    if spec:
        kind = spec.get("type")
        try:
            if kind == "github_release":
                repo = spec["repo"]
                raw = http_get(
                    f"https://api.github.com/repos/{repo}/releases/latest",
                    "application/vnd.github+json",
                )
                data = json.loads(raw)
                tag = data.get("tag_name")
                html_url = data.get("html_url") or f"https://github.com/{repo}/releases"
                return (norm_ver(tag) if tag else None), html_url, "github"
            if kind == "aur":
                ver, url = check_aur(spec["pkg"])
                return ver, url, "aur"
            if kind == "arch":
                ver, url = check_arch_official(spec["pkg"])
                return ver, url, "arch"
        except Exception as e:
            print(f"  [warn] upstream check failed for {name}: {e}")
        return None, None, kind or "core"

    # Skip BlizzOS internal / hardware packages
    low = name.lower()
    if low in INTERNAL_EXACT or low.startswith(INTERNAL_PREFIXES):
        return None, None, "core"

    # Auto-detect: try Arch Official first, then AUR
    ver, url = check_arch_official(name)
    if ver:
        return ver, url, "arch"
    ver, url = check_aur(name)
    if ver:
        return ver, url, "aur"
    return None, None, "core"


def categorize(name: str, desc: str) -> str:
    n = name.lower()
    if any(k in n for k in ("sheng", "braun", "libcamera", "libssc", "libva", "linux-blizzos", "vela")):
        return "hardware"
    if n.startswith(("blizzos-", "droidloom-")) or n in ("glacier", "zero", "greetd", "gnome-keyring-bin", "quickshell-bin"):
        return "system"
    return "apps"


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

    raw_pkgs = parsed.get("packages", [])

    def process_pkg(pkg: dict) -> dict:
        name = pkg["name"]
        version = str(pkg.get("version", ""))
        fname = pkg.get("file", "")
        asset = assets_by_name.get(fname, {})

        upstream_ver, upstream_url, source_type = check_upstream(name, upstream_cfg.get(name))
        has_update = bool(upstream_ver and ver_tuple(upstream_ver) > ver_tuple(version))

        ship_cmd = ""
        if source_type == "arch":
            ship_cmd = f"frost-ship {name}"
        elif source_type == "aur":
            ship_cmd = f"frost-ship --aur {name}"

        return {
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
            "source_type": source_type,
            "frost_ship_cmd": ship_cmd,
            "upstream_version": upstream_ver,
            "upstream_url": upstream_url,
            "has_update": has_update,
        }

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
        packages = list(ex.map(process_pkg, raw_pkgs))

    packages.sort(key=lambda p: (not p["has_update"], p["name"].lower()))
    updates = [
        {
            "name": p["name"],
            "current": p["version"],
            "upstream": p["upstream_version"],
            "url": p["upstream_url"] or "",
            "cmd": p["frost_ship_cmd"] or f"frost build ~/blizzos/recipes/{p['name']}/recipe.toml",
        }
        for p in packages
        if p["has_update"]
    ]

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
            "| Package | Current | Upstream | Update Command | Release |",
            "|---|---|---|---|---|",
        ]
        for u in updates:
            link = f"[Upstream]({u['url']})" if u["url"] else "-"
            lines.append(f"| `{u['name']}` | `{u['current']}` | **`{u['upstream']}`** | `{u['cmd']}` | {link} |")
        UPDATES_MD.write_text("\n".join(lines) + "\n", encoding="utf-8")
    elif UPDATES_MD.exists():
        UPDATES_MD.unlink()


if __name__ == "__main__":
    main()
