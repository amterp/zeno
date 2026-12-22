"""One page of the findings that work and look wrong, for the owner to rule on by number."""

import base64
import html

PAGE = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<style>
:root {{ color-scheme: light dark; --text: light-dark(#1d1d1f, #e8e8ea); --faint: light-dark(#5f6066, #a1a2a9);
  --back: light-dark(#fff, #18181b); --line: light-dark(#d9d9de, #37373d); }}
body {{ margin: 0 auto; padding: 32px 24px 64px; max-width: 1100px; font: 15px/1.5 -apple-system, sans-serif;
  color: var(--text); background: var(--back); }}
h1 {{ font-size: 22px; margin: 0 0 4px; }}
header p, .where {{ color: var(--faint); margin: 0; }}
article {{ border-top: 1px solid var(--line); margin-top: 32px; padding-top: 20px; }}
h2 {{ font-size: 17px; margin: 0; text-wrap: balance; }}
h2 b {{ display: inline-block; min-width: 1.8em; font-variant-numeric: tabular-nums; }}
.said {{ margin: 8px 0 12px; white-space: pre-line; max-width: 75ch; }}
.where {{ font-size: 13px; }}
img {{ display: block; max-width: 100%; border: 1px solid var(--line); margin-top: 12px; }}
</style></head><body>
<header><h1>{title}</h1><p>{summary}</p></header>
{articles}
</body></html>
"""
ARTICLE = """<article id="n{number}"><h2><b>{number}</b>{title}</h2>
<p class="said">{said}</p><p class="where">{where}</p>{picture}</article>"""


def page(run, findings):
    articles = []
    for number, finding in enumerate(findings, 1):
        screen = finding.dir / "screen.png"
        picture = "<p class=\"where\">There is no screenshot.</p>"
        if screen.exists():
            data = base64.b64encode(screen.read_bytes()).decode()
            picture = f'<img alt="{html.escape(finding.about["title"])}" src="data:image/png;base64,{data}">'
        said = finding.read("finding.md").replace("## ", "")
        where = " · ".join(filter(None, [finding.id, finding.about["area"], finding.about["charter"]]))
        articles.append(ARTICLE.format(number=number, title=html.escape(finding.about["title"]), said=html.escape(said),
                                       where=html.escape(where), picture=picture))
    count = f"{len(findings)} thing{'' if len(findings) == 1 else 's'}"
    summary = (f"{count} that work and look wrong to an agent. Nothing here has been changed. "
               "Answer with the numbers to fix, and the ones to leave.")
    return PAGE.format(title=f"How Zeno looks: QA run of {run}", summary=summary, articles="\n".join(articles))
