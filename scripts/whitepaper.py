#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["Markdown==3.8.2"]
# ///
"""Render docs/whitepaper.md as one offline HTML file. Run with uv run scripts/whitepaper.py."""

import re
import subprocess
from pathlib import Path
from urllib.parse import urljoin

import markdown

REPOSITORY = "https://github.com/gabriel/swift-depot"
STYLE = """
:root { color-scheme:light dark; --ink:#202725; --paper:#fffefa; --link:#075ca0; --line:#ccd4cf }
@media (prefers-color-scheme: dark) {
  :root { --ink:#efefed; --paper:#171a1b; --link:#93cdff; --line:#424849 }
}
body { margin:0; color:var(--ink); background:var(--paper); font:1.125rem/1.65 Georgia,serif }
main { width:min(100% - 2.4rem,48rem); margin:auto; padding:clamp(2rem,7vw,5rem) 0 }
h1,h2,h3,table,h1+p,footer { font-family:system-ui,sans-serif }
h1,h2,h3 { line-height:1.18; text-wrap:balance; letter-spacing:-.025em; scroll-margin-top:2rem }
h1 { font-size:clamp(2rem,6vw,3rem); margin:0 0 1rem }
h2,footer { margin:2.25em 0 .65em; padding-top:1.15em; border-top:1px solid var(--line) }
h2 { font-size:1.5rem }
h3 { margin-top:1.9em; font-size:1.2rem }
a { color:var(--link); text-underline-offset:.16em }
h1+p,footer { font-size:.92rem; margin-bottom:2rem }
p,li { overflow-wrap:anywhere }
ol,ul { padding-left:1.35em }
li { padding-left:.2em; margin-bottom:.7em }
code { font:.86em/1.5 ui-monospace,Menlo,monospace }
pre,.scroll { max-width:100%; overflow:auto; margin:1.4em 0 }
pre { font-size:1rem; padding:.85rem; border-left:2px solid var(--line) }
table { width:100%; border-collapse:collapse; font: .92rem/1.55 system-ui,sans-serif;
        font-variant-numeric:tabular-nums; text-align:left }
th,td { padding:.7em .75em .7em 0; vertical-align:top; border-bottom:1px solid var(--line) }
th { white-space:nowrap }
td:first-child { min-width:6em; font-weight:550 }
@media print {
  :root { --ink:#111; --paper:white; --link:#111 }
  body { font-size:11pt }
  main { width:100%; padding:0 }
  h1,h2,h3 { break-after:avoid }
  h2 { font-size:15pt; margin-top:1.2em; padding-top:.8em }
  table,pre { font-size:9pt }
  .scroll,pre { overflow:visible }
  pre,tr { break-inside:avoid }
  footer { display:none }
}
""".strip()


def render(source, revision):
    body = markdown.markdown(source, extensions=["fenced_code", "tables", "toc", "sane_lists"])
    # Preserve internal anchors. Resolve source links even when opened as file://.
    base = f"{REPOSITORY}/blob/{revision}/docs/"
    body = re.sub(r'href="([^"#][^"]*)"', lambda m: f'href="{urljoin(base, m[1])}"', body)
    body = body.replace("<pre>", '<pre tabindex="0">')
    body = body.replace("<table>", '<div class="scroll" tabindex="0"><table>')
    body = body.replace("</table>", "</table></div>")
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Build a Swift dependency once · SwiftDepot</title>
<style>{STYLE}</style>
</head>
<body>
<main id="top">
{body}
<footer><a href="#top">Back to top</a> · <a href="{REPOSITORY}">SwiftDepot on GitHub</a></footer>
</main>
</body>
</html>
"""


def main():
    root = Path(__file__).resolve().parents[1]
    rev = subprocess.run(["git", "rev-parse", "HEAD"], cwd=root, capture_output=True, text=True)
    revision = rev.stdout.strip() if rev.returncode == 0 else "main"
    source = (root / "docs/whitepaper.md").read_text(encoding="utf-8")
    path = root / "target/whitepaper/index.html"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(render(source, revision), encoding="utf-8")
    print(path)


if __name__ == "__main__":
    main()
