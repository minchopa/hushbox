"""Regenerate THIRD_PARTY_LICENSES.md: full license texts of every third-party crate.

Usage (from the repository root, after `cargo fetch`):
    cargo metadata --format-version 1 --locked > meta.json
    python3 -I scripts/gen_third_party_licenses.py meta.json > THIRD_PARTY_LICENSES.md

Texts come from the license files inside each crate package (LICENSE*, COPYING*,
NOTICE*, COPYRIGHT*, UNLICENSE*, and the manifest's license-file). Identical
texts are printed once with the list of crates that use them. A crate whose
package has no license file gets the standard text of its declared license,
with its declared authors as the copyright holders. No local paths are printed.
"""

import hashlib
import json
import os
import re
import sys

FILE_RE = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)", re.I)

MIT = """Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

BSD3 = """Copyright (c) {holders}

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""


def clean(text):
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").split("\n")]
    return "\n".join(lines).strip("\n")


def license_files(pkg):
    root = os.path.dirname(pkg["manifest_path"])
    names = set()
    if os.path.isdir(root):
        names.update(f for f in os.listdir(root) if FILE_RE.match(f))
    if pkg.get("license_file"):
        names.add(pkg["license_file"])
    out = []
    for name in sorted(names):
        path = os.path.normpath(os.path.join(root, name))
        if os.path.isfile(path):
            with open(path, encoding="utf-8", errors="replace") as fh:
                out.append(clean(fh.read()))
    return out


def reference_text(packages, wanted, name_re):
    """A verbatim copy of a long standard license text from some crate package."""
    for pkg in packages:
        if wanted not in (pkg.get("license") or ""):
            continue
        root = os.path.dirname(pkg["manifest_path"])
        if not os.path.isdir(root):
            continue
        for f in sorted(os.listdir(root)):
            if re.match(name_re, f, re.I):
                with open(os.path.join(root, f), encoding="utf-8", errors="replace") as fh:
                    text = clean(fh.read())
                if len(text) > 5000:
                    return text
    return None


def fallback(pkg, apache, mpl):
    lic = (pkg.get("license") or "").replace("/", " OR ")
    holders = ", ".join(a.split("<")[0].strip() for a in pkg.get("authors") or []) or (
        f"the {pkg['name']} authors"
    )
    choices = [c.strip() for c in re.split(r"\bOR\b", lic)]
    if "MIT" in choices:
        return "MIT", MIT.format(holders=holders)
    if "BSD-3-Clause" in choices:
        return "BSD-3-Clause", BSD3.format(holders=holders)
    if "Apache-2.0" in choices and apache:
        return "Apache-2.0", apache
    if "MPL-2.0" in choices and mpl:
        return "MPL-2.0", mpl
    return lic, None


def main():
    meta = json.load(open(sys.argv[1], encoding="utf-8"))
    packages = sorted(
        (p for p in meta["packages"] if p.get("source")),
        key=lambda p: (p["name"], p["version"]),
    )
    apache = reference_text(packages, "Apache-2.0", r"^LICEN[CS]E[-_.]?APACHE")
    mpl = reference_text(packages, "MPL-2.0", r"^LICEN[CS]E")

    groups = {}
    order = []
    missing = []
    for pkg in packages:
        label = f"{pkg['name']} {pkg['version']} ({pkg.get('license') or 'see license file'})"
        texts = license_files(pkg)
        if not texts:
            missing.append(pkg)
            continue
        for text in texts:
            key = hashlib.sha256(text.encode()).hexdigest()
            if key not in groups:
                groups[key] = (text, [])
                order.append(key)
            groups[key][1].append(label)

    mpl_crates = [p for p in packages if "MPL-2.0" in (p.get("license") or "")]
    out = [
        "# Third-Party Licenses",
        "",
        "Full license texts of the third-party Rust crates Hushbox depends on, for all",
        "target platforms (not every crate ships in every build). The crate list with",
        "versions and SPDX expressions is in `THIRD_PARTY_NOTICES.md`.",
        "",
        "Generated by `scripts/gen_third_party_licenses.py` from the license files inside",
        "each crate package. Identical texts appear once, followed by the crates that use it.",
        "",
        "## Source code of MPL-2.0 crates",
        "",
        "These crates are used unmodified under the Mozilla Public License 2.0. Their",
        "source code is available from crates.io:",
        "",
    ]
    for p in mpl_crates:
        out.append(f"- {p['name']} {p['version']}: https://crates.io/crates/{p['name']}/{p['version']}")
    out += ["", "## License texts", ""]
    for i, key in enumerate(order, 1):
        text, labels = groups[key]
        out.append(f"### Text {i}")
        out.append("")
        out.append("Used by: " + "; ".join(labels))
        out.append("")
        out.append("````text")
        out.append(text)
        out.append("````")
        out.append("")
    out += [
        "## Crates whose package has no license file",
        "",
        "Each gets the standard text of a license it declares; the copyright holders",
        "are the authors listed in its `Cargo.toml`.",
        "",
    ]
    for pkg in missing:
        lic, text = fallback(pkg, apache, mpl)
        out.append(f"### {pkg['name']} {pkg['version']} ({pkg.get('license')}), text used: {lic}")
        out.append("")
        if text:
            out.append("````text")
            out.append(text)
            out.append("````")
        else:
            out.append("No standard text available; see the crate on crates.io.")
        out.append("")
    sys.stdout.buffer.write(("\n".join(out).rstrip("\n") + "\n").encode("utf-8"))


if __name__ == "__main__":
    main()
