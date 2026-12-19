#!/usr/bin/env python3
import pathlib
import re
import subprocess

UI_DIR = pathlib.Path(__file__).resolve().parent.parent
TAILWIND = pathlib.Path.home() / ".local/bin/tailwindcss"

FORBIDDEN = [
    "outline-",
    "ring-",
    "backdrop-blur",
    "backdrop-filter",
    "box-shadow",
    "shadow-",
    "linearGradient",
    "bg-clip-text",
    "transition-all",
    "text-[10px]",
    "text-[11px]",
    "confirm(",
    "animate-pulse",
    'stroke="currentColor"',
    "http://",
    "https://",
]


def check_tailwind() -> None:
    cmd = [
        str(TAILWIND),
        "-i",
        str(UI_DIR / "css/input.css"),
        "-o",
        str(UI_DIR / "css/app.css"),
        "--minify",
    ]
    res = subprocess.run(cmd, check=False, cwd=str(UI_DIR), capture_output=True, text=True, timeout=30)
    if res.returncode != 0:
        raise SystemExit(f"tailwindcss failed: {res.stderr}")
    out_css = UI_DIR / "css/app.css"
    if not out_css.exists() or out_css.stat().st_size < 1000:
        raise SystemExit("compiled css/app.css is missing or too small")


def check_vendor_alpine() -> None:
    alpine = UI_DIR / "vendor/alpine.min.js"
    if not alpine.exists() or alpine.stat().st_size < 10_000:
        raise SystemExit("vendor/alpine.min.js missing or truncated")


def extract_i18n_keys(text: str, lang: str) -> set[str]:
    m = re.search(rf"\b{lang}:\s*\{{(.*?)\n  \}}", text, re.DOTALL)
    if not m:
        raise SystemExit(f"missing {lang} dictionary in i18n.js")
    return set(re.findall(r"^\s+([a-z0-9_]+):", m.group(1), re.MULTILINE))


def check_i18n() -> None:
    text = (UI_DIR / "js/i18n.js").read_text(encoding="utf-8")
    en_keys = extract_i18n_keys(text, "en")
    id_keys = extract_i18n_keys(text, "id")
    only_en = sorted(en_keys - id_keys)
    only_id = sorted(id_keys - en_keys)
    if only_en or only_id:
        raise SystemExit(f"i18n key mismatch: only_en={only_en}, only_id={only_id}")
    if len(en_keys) < 40:
        raise SystemExit(f"unexpectedly few i18n keys: {len(en_keys)}")
    print(f"[+] i18n parity verified: {len(en_keys)} keys match 100% (en == id)")


def check_mobile_ergonomics() -> None:
    html = (UI_DIR / "index.html").read_text(encoding="utf-8")
    css = (UI_DIR / "css/input.css").read_text(encoding="utf-8")
    for req in ["viewport-fit=cover", "interactive-widget=resizes-content", "env(safe-area-inset-top)", "env(safe-area-inset-bottom)"]:
        if req not in html:
            raise SystemExit(f"index.html missing mobile ergonomics token: {req}")
    for req in ["100dvh", "overflow-x: clip", "font-size: 16px !important"]:
        if req not in css:
            raise SystemExit(f"input.css missing mobile ergonomics rule: {req}")
    print("[+] Mobile thumb ergonomics gate passed")


def check_anti_slop() -> None:
    targets = [
        UI_DIR / "index.html",
        UI_DIR / "css/input.css",
        UI_DIR / "js/app.js",
        UI_DIR / "js/i18n.js",
    ]
    violations = []
    for path in targets:
        txt = path.read_text(encoding="utf-8")
        if re.search(r"\bborder-(?!radius)", txt):
            violations.append(f"{path.name}: forbidden border-* utility/property")
        for pat in FORBIDDEN:
            if pat in txt:
                violations.append(f"{path.name}: forbidden pattern '{pat}'")
    if violations:
        raise SystemExit("UI anti-slop violations:\n  " + "\n  ".join(violations))
    print("[+] Borderless solid matte & zero-CDN gate passed (0 violations)")


def main() -> None:
    check_tailwind()
    check_vendor_alpine()
    check_i18n()
    check_mobile_ergonomics()
    check_anti_slop()
    print("[+] All Android UI verification checks PASSED")


if __name__ == "__main__":
    main()
