#!/usr/bin/env python3
"""Makes the download for a release: Captionarr-VERSION-windows.zip and update-only.bin (what the Update button takes).

    python3 scripts/package.py EXE PARTS OUT [EXTRA_LICENSE_FILE…]

PARTS is a folder with WebView2Loader.dll, tesseract/ and whisper-vulkan/."""
import json, pathlib, shutil, subprocess, sys, tomllib, zipfile

root = pathlib.Path(__file__).resolve().parent.parent
exe, parts, out, extra = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3]), sys.argv[4:]
version = tomllib.loads((root / "Cargo.toml").read_text())["package"]["version"]
out.mkdir(parents=True, exist_ok=True)

meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--filter-platform", "x86_64-pc-windows-gnu"],
                                 cwd=root, capture_output=True, text=True, check=True).stdout)
texts = {}
for p in meta["packages"]:
    if p["name"] == "captionarr":
        continue
    home = pathlib.Path(p["manifest_path"]).parent
    for f in sorted(home.iterdir()):
        if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")):
            texts.setdefault(f.read_text(errors="replace").strip(), []).append(f"{p['name']} {p['version']}")
for f in extra:
    name, path = f.split("=", 1)
    texts.setdefault(pathlib.Path(path).read_text(errors="replace").strip(), []).append(name)
line = "=" * 100
licenses = (root / "THIRD-PARTY.md").read_text() + "\n" + (root / "ui/fonts/LICENSES.txt").read_text()
licenses += "".join(f"\n{line}\n{', '.join(sorted(set(n)))}\n{line}\n{t}\n" for t, n in texts.items())

z = out / f"Captionarr-{version}-windows.zip"
with zipfile.ZipFile(z, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as a:
    a.write(exe, "Captionarr/captionarr.exe")
    a.writestr("Captionarr/LICENSES.txt", licenses.replace("\r\n", "\n").replace("\n", "\r\n"))
    a.writestr("Captionarr/README.txt", "Start captionarr.exe. Keep these files together.\r\n\r\n"
               "Windows may say it protected your PC, because the program isn't signed: click More info, then Run anyway.\r\n\r\n"
               "How to set it up: https://github.com/sinfrogmedia/captionarr#install\r\n")
    a.write(parts / "WebView2Loader.dll", "Captionarr/WebView2Loader.dll")
    for d in ("tesseract", "whisper-vulkan"):
        for f in sorted((parts / d).rglob("*")):
            if f.is_file():
                a.write(f, f"Captionarr/{d}/{f.relative_to(parts / d)}")
shutil.copy(exe, out / "update-only.bin")
print(z, z.stat().st_size, len(texts), "license texts")
