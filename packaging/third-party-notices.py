"""Writes THIRD-PARTY-NOTICES.txt from cargo-about's JSON (audit 2026-11-14 B3).

Run by packaging/third-party-notices.sh and packaging/windows/build-msi.ps1
with the bundled CPython (standard library only):

    python3 -I third-party-notices.py <cargo-about.json> <notices-copyright.toml> <out>
        [<title> <file>]...

Part 1 lists every licence text cargo-about found with the crates that use
it. A text that is a bare template ("Copyright (c) <year> <copyright
holders>", from a crate that ships no licence file of its own) is written
once per crate with the template line replaced by that crate's notice from
notices-copyright.toml. Fails if such a crate has no entry there, or if any
template line is left in part 1. Part 2 appends each (title, file) section.
"""

import json
import re
import sys
import tomllib

PLACEHOLDER = re.compile(r"<\s*(year|copyright holders?|owner|organi[sz]ation|name of author)\s*>", re.IGNORECASE)
RULE = "-" * 72
BAR = "=" * 72


def crate_line(c):
    repo = f" ({c['repository']})" if c.get("repository") else ""
    return f"  - {c['name']} {c['version']}{repo}"


def block(name, crates, text):
    used = "\n".join(crate_line(c) for c in crates)
    return f"\n{RULE}\n{name}\nUsed by:\n{used}\n{RULE}\n\n{text}\n"


def main(argv):
    if len(argv) < 4 or (len(argv) - 4) % 2:
        sys.exit("usage: third-party-notices.py <json> <copyright.toml> <out> [<title> <file>]...")
    about = json.load(open(argv[1], encoding="utf-8"))
    with open(argv[2], "rb") as f:
        supplement = tomllib.load(f)

    out = [
        "THIRD-PARTY NOTICES FOR LASAIR\n\n"
        "Lasair is licensed under MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE,\n"
        "shipped beside this file). It contains third-party software, listed below\n"
        "with the licence each is used under and that licence's full text.\n"
        f"\n{BAR}\nPART 1. RUST CRATES LINKED INTO THE LASAIR PROGRAMS\n{BAR}\n\n"
        "Licences used (number of crates):\n"
    ]
    out += [f"  - {o['name']} ({o['count']})\n" for o in about["overview"]]

    missing = []
    for lic in about["licenses"]:
        crates = [u["crate"] for u in lic["used_by"]]
        text = lic["text"]
        if not PLACEHOLDER.search(text):
            out.append(block(lic["name"], crates, text))
            continue
        for c in crates:
            entry = supplement.get(c["name"])
            if entry is None:
                missing.append(f"{c['name']} {c['version']} ({lic['id']})")
                continue
            lines = [entry["notice"] if PLACEHOLDER.search(ln) else ln for ln in text.splitlines()]
            out.append(block(lic["name"], [c], "\n".join(lines)))
    if missing:
        sys.exit(
            "error: these crates' licence text is a template with no copyright holder; add each "
            "to packaging/notices-copyright.toml with its notice and where it was taken from:\n  "
            + "\n  ".join(missing)
        )
    part1 = "".join(out)
    left = sorted({m.group(0) for m in PLACEHOLDER.finditer(part1)})
    if left:
        sys.exit(f"error: the Rust crate notices still contain template placeholders: {left}")

    sections = argv[4:]
    if sections:
        out.append(f"\n{BAR}\nPART 2. OTHER COMPONENTS IN THIS INSTALLER\n{BAR}\n")
    for title, path in zip(sections[::2], sections[1::2]):
        with open(path, encoding="utf-8", errors="replace") as f:
            out.append(f"\n{RULE}\n{title}\n{RULE}\n\n{f.read()}")
    with open(argv[3], "w", encoding="utf-8", newline="\n") as f:
        f.write("".join(out))


if __name__ == "__main__":
    main(sys.argv)
