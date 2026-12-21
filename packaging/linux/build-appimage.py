#!/usr/bin/env python3
"""Build a versioned x86-64 Marquee Launcher AppImage from the workspace."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess as sp
import tempfile

from PIL import Image

LINUX = Path(__file__).resolve().parent
ROOT = LINUX.parents[1]
DIST = ROOT / "dist"
APP = "MarqueeLauncher"
APP_ID = "app.marqueelauncher.MarqueeLauncher"
TARGET = "x86_64-unknown-linux-gnu"
CACHE = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "marquee-appimage"

# Match Marquee Player's pinned packaging tools and CJK font.
NOTO = "https://raw.githubusercontent.com/notofonts/noto-cjk/523d033d6cb47f4a80c58a35753646f5c3608a78"
DOWNLOADS = {
    "appimagetool-1.9.1-x86_64.AppImage": (
        "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage",
        "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"),
    "runtime-20251108-x86_64": (
        "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64",
        "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"),
    "NotoSansCJK-Regular-2.004.ttc": (
        NOTO + "/Sans/OTC/NotoSansCJK-Regular.ttc",
        "b76b0433203017ca80401b2ee0dd69350349871c4b19d504c34dbdd80541690a"),
    "NotoSansCJK-2.004-LICENSE.txt": (
        NOTO + "/LICENSE",
        "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2"),
}
# Library name, Debian package, Arch package.
KEYBOARD = (
    ("libxkbcommon.so.0", "libxkbcommon0", "libxkbcommon"),
    ("libxkbcommon-x11.so.0", "libxkbcommon-x11-0", "libxkbcommon-x11"),
    ("libxcb-xkb.so.1", "libxcb-xkb1", "libxcb"),
)


def fetch(cache, name):
    url, digest = DOWNLOADS[name]
    path = cache / name
    if not path.exists():
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            part = Path(tmp) / name
            sp.run(["curl", "-fsSL", "--retry", "3", url, "-o", part], check=True)
            if hashlib.sha256(part.read_bytes()).hexdigest() != digest:
                raise SystemExit(f"Checksum mismatch for {name}")
            part.replace(path)
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise SystemExit(f"Invalid cached file {path}")
    return path


def build(sysroot):
    target = Path(os.environ.get("CARGO_TARGET_DIR") or CACHE / "target").resolve()
    env = dict(os.environ, MARQUEE_RELEASE_BUILD="1", CARGO_TARGET_DIR=str(target))
    remap = [f"--remap-path-prefix={src}={dst}" for src, dst in
             [(Path.home(), "/home/build"), (ROOT, "/src"), (target, "/target")]]
    flags = env.get("CARGO_ENCODED_RUSTFLAGS", "").split("\x1f") if env.get(
        "CARGO_ENCODED_RUSTFLAGS") else env.get("RUSTFLAGS", "").split()
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags + remap)
    # Keep lookups private to the launcher. Wine must see its own system libraries.
    args = ["-C", "link-arg=-Wl,-rpath,$ORIGIN/../lib"]
    if sysroot != Path("/"):
        lib = sysroot / "usr/lib/x86_64-linux-gnu"
        env.update(OPENSSL_INCLUDE_DIR=str(sysroot / "usr/include"), OPENSSL_LIB_DIR=str(lib),
                   OPENSSL_STATIC="0", CFLAGS=f"-I{sysroot}/usr/include/x86_64-linux-gnu")
        args += ["-L", f"native={lib}", "-L", f"native={sysroot}/lib/x86_64-linux-gnu",
                 "-C", f"link-arg=--sysroot={sysroot}"]
    sp.run(["cargo", "rustc", "--release", "--locked", "-p", "marquee-slint",
            "--bin", "marquee-slint", "--target", TARGET, "--", *args], env=env, check=True)
    binary = target / TARGET / "release/marquee-slint"
    version = (ROOT / "slint-app/.app-version").read_text().strip()
    if not re.fullmatch(r"\d{4}\.\d+\.\d+\.\d+", version):
        raise SystemExit("Invalid release number")
    check_version(binary, version)
    return binary, version


def check_version(binary, version, *args):
    output = sp.check_output([binary, *args, "--version"], text=True, timeout=30)
    if output.strip() != f"Marquee Launcher {version}":
        raise SystemExit(f"Unexpected version from {binary}: {output}")


def crate_notices():
    """Follow normal Linux dependencies, like .cargo/third-party-notices.ps1."""
    meta = json.loads(sp.check_output(["cargo", "metadata", "--locked", "--format-version", "1",
                                      "--filter-platform", TARGET]))
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    own = set(meta["workspace_members"])
    todo = [next(k for k in own if pkgs[k]["name"] == "marquee-slint")]
    seen = set()
    while todo:
        key = todo.pop()
        if key in seen:
            continue
        seen.add(key)
        for dep in nodes[key]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]) and not any(
                    "proc-macro" in t["kind"] for t in pkgs[dep["pkg"]]["targets"]):
                todo.append(dep["pkg"])
    for pkg in sorted((pkgs[k] for k in seen - own), key=lambda p: (p["name"], p["version"])):
        folder = Path(pkg["manifest_path"]).parent
        files = [p for p in folder.iterdir() if p.is_file()
                 and re.match("LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE", p.name, re.I)]
        if not files:
            files = [p for p in (folder / "LICENSES").glob("*") if p.is_file()]
        if not files and pkg["license_file"]:
            files = [folder / pkg["license_file"]]
        yield f"{pkg['name']} {pkg['version']}  {pkg['license'] or ''}"
        yield f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"
        for path in sorted(files):
            yield path.read_text(errors="replace")


def parse_version(text):
    if not re.fullmatch(r"\d+(?:\.\d+)+", text):
        raise SystemExit(f"Invalid version: {text}")
    return tuple(int(part) for part in text.split("."))


def check_glibc(app, limit):
    newest = None
    for path in sorted(app.rglob("*")):
        if not path.is_file() or path.is_symlink():
            continue
        with path.open("rb") as f:
            if f.read(4) != b"\x7fELF":
                continue
        res = sp.run(["objdump", "-T", path], text=True, capture_output=True)
        for line in res.stdout.splitlines():
            if "*UND*" not in line:
                continue
            for match in re.finditer(r"GLIBC_(\d+(?:\.\d+)+)", line):
                ver = parse_version(match.group(1))
                if newest is None or ver > newest[0]:
                    newest = (ver, match.group(1), path.relative_to(app))
                if limit is not None and ver > limit:
                    rel = path.relative_to(app)
                    cap = ".".join(map(str, limit))
                    raise SystemExit(f"{rel} requires GLIBC_{match.group(1)}, above --max-glibc {cap}")
    return newest


def find(paths):
    for path in paths:
        if path.is_file():
            return path
    raise SystemExit("Missing file. Looked in " + ", ".join(map(str, paths)))


def validate_desktop(path):
    """Allow Desktop Entry 1.5 keys that Ubuntu 22.04's desktop-file-utils 0.26 predates."""
    res = sp.run(["desktop-file-validate", path], text=True, capture_output=True)
    output = (res.stdout or "") + (res.stderr or "")
    if output.strip():
        print(output.rstrip())
    if res.returncode == 0:
        return
    unknown = (
        'key "SingleMainWindow" in group "Desktop Entry", but keys extending',
        'key "PrefersNonDefaultGPU" in group "Desktop Entry", but keys extending',
    )
    errors = [line for line in output.splitlines()
              if "error:" in line and not any(u in line for u in unknown)]
    if errors or not output.strip():
        raise SystemExit(f"desktop-file-validate failed for {path}")


def stage(app, binary, version, sysroot, noto, license_file):
    share = app / "usr/share"
    doc = share / "doc/marquee-launcher"
    lib = app / "usr/lib"
    fonts = share / "fonts/marquee-launcher"
    exe = app / "usr/bin" / APP
    desktop = f"{APP_ID}.desktop"
    meta = share / "metainfo" / f"{APP_ID}.metainfo.xml"
    symbols = DIST / "symbols" / version / "linux"
    for d in [exe.parent, lib, doc, fonts, meta.parent, share / "applications",
              share / "marquee-launcher", symbols]:
        d.mkdir(parents=True, exist_ok=True)

    debug = symbols / f"{APP}.debug"
    sp.run(["objcopy", "--only-keep-debug", binary, debug], check=True)
    sp.run(["objcopy", "--strip-unneeded", f"--add-gnu-debuglink={debug}", binary, exe], check=True)
    exe.chmod(0o755)
    shutil.copy2(exe, symbols / APP)
    data = exe.read_bytes()
    if any(os.fsencode(p) + b"/" in data for p in (ROOT, Path.home())):
        raise SystemExit("Local build path in release binary")
    shutil.copyfile(LINUX / "AppRun", app / "AppRun")
    (app / "AppRun").chmod(0o755)
    shutil.copyfile(LINUX / desktop, share / "applications" / desktop)
    shutil.copyfile(LINUX / desktop, app / desktop)
    xml = (LINUX / meta.name).read_text()
    release_date = datetime.date(*map(int, version.split(".")[:3]))
    meta.write_text(xml.replace("@VERSION@", version).replace("@DATE@", release_date.isoformat()))
    validate_desktop(app / desktop)
    sp.run(["appstreamcli", "validate", "--no-net", "--explain", meta], check=True)
    icon = f"{APP_ID}.png"
    with Image.open(ROOT / "slint-app/assets/icon.png") as original:
        for size in (16, 22, 24, 32, 48, 64, 128, 256):
            dest = share / "icons/hicolor" / f"{size}x{size}" / "apps"
            dest.mkdir(parents=True)
            original.resize((size, size), getattr(Image, "Resampling", Image).LANCZOS).save(dest / icon)
    shutil.copyfile(ROOT / "slint-app/assets/icon.png", app / icon)
    (app / ".DirIcon").symlink_to(icon)

    usr = sysroot / "usr"
    for name, _, _ in KEYBOARD:
        src = find([usr / d / name for d in ("lib/x86_64-linux-gnu", "lib64", "lib")])
        shutil.copyfile(src, lib / name)
        sp.run(["patchelf", "--set-rpath", "$ORIGIN", lib / name], check=True)
    for name in ("DejaVuSans.ttf", "DejaVuSans-Bold.ttf"):
        src = find([usr / "share/fonts" / d / name for d in ("truetype/dejavu", "TTF", "dejavu-sans-fonts")])
        shutil.copyfile(src, fonts / name)
    shutil.copyfile(noto, fonts / "NotoSansCJK-Regular.ttc")
    shutil.copyfile(LINUX / "fonts.conf", share / "marquee-launcher/fonts.conf")
    shutil.copyfile(ROOT / "LICENSE", doc / "LICENSE.txt")
    shutil.copyfile(ROOT / "README.md", doc / "README.md")
    with (doc / "THIRD-PARTY-NOTICES.txt").open("w") as out:
        print(f"Marquee Launcher {version}, Copyright © 2026 Offbeat\n"
              "Source: https://github.com/OffbeatDX/MarqueeLauncher\n"
              "The launcher source is GPL-3.0-or-later. This combined binary uses Slint "
              "under GPL-3.0-only. See LICENSE.txt.", file=out)
        for line in crate_notices():
            print(line, file=out)
        for name, deb, arch in (*KEYBOARD, ("DejaVu Sans", "fonts-dejavu-core", "ttf-dejavu")):
            path = find([usr / "share/doc" / deb / "copyright",
                         usr / "share/licenses" / arch / "LICENSE",
                         usr / "share/licenses" / arch / "COPYING"])
            print(name, path.read_text(), sep="\n", file=out)
        print("Noto Sans CJK", license_file.read_text(), sep="\n", file=out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sysroot", type=Path, default=Path("/"),
                        help="optional Debian-style x86-64 sysroot for linking and packaged libraries")
    parser.add_argument("--max-glibc",
                        help="fail if any packaged ELF requires a newer GLIBC symbol version (e.g. 2.35)")
    opts = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise SystemExit("Build on x86-64 Linux")
    max_glibc = parse_version(opts.max_glibc) if opts.max_glibc else None
    sysroot = opts.sysroot.resolve()
    os.chdir(ROOT)
    for tool in ("cargo", "curl", "objcopy", "objdump", "patchelf", "appstreamcli", "desktop-file-validate"):
        if not shutil.which(tool):
            raise SystemExit(f"{tool} is required")
    cache = CACHE / "tools"
    cache.mkdir(parents=True, exist_ok=True)
    tool, runtime, font, license_file = [fetch(cache, name) for name in DOWNLOADS]
    tool.chmod(0o755)
    binary, version = build(sysroot)
    output = DIST / f"{APP}-{version}-x86_64.AppImage"
    DIST.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=DIST, prefix=".appimage-") as tmp:
        app = Path(tmp) / f"{APP}.AppDir"
        stage(app, binary, version, sysroot, font, license_file)
        newest = check_glibc(app, max_glibc)
        image = Path(tmp) / output.name
        sp.run([tool, "--no-appstream", "--runtime-file", runtime, app, image], check=True,
               env=dict(os.environ, ARCH="x86_64", APPIMAGE_EXTRACT_AND_RUN="1"))
        image.chmod(0o755)
        check_version(image, version, "--appimage-extract-and-run")
        image.replace(output)
    digest = hashlib.sha256(output.read_bytes()).hexdigest()
    output.with_suffix(".AppImage.sha256").write_text(f"{digest}  {output.name}\n")
    glibc_note = f"\nMax glibc: GLIBC_{newest[1]} ({newest[2]})" if newest else ""
    print(f"{output}\nSHA-256 {digest}{glibc_note}")


if __name__ == "__main__":
    main()
