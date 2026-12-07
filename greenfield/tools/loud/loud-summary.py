#!/usr/bin/env python3
"""loud-summary.py: the loud errors of one run, each with its owner, so none goes unnoticed
(AGENTS.md: "Unexpected input fails loudly", "Read the loud errors after every game run").

    python3 -I greenfield/tools/loud/loud-summary.py <run dir | log files...> [--tasks F] [--owners F ...]
                                                     [--issues [--repo OWNER/REPO]]
                                                     [--strict] [--out F] [--color auto|always|never]

Reads the run's log.txt and vk.log (or the files given), finds every rule-32 / invariant error that
`umem::loud` (greenfield/umem/src/loud.rs) or `victory_hle::loud` (crates/victory-hle/src/loud.rs) reported, and
writes loud.txt into the run dir: one line per kind (hits, first seen), then each kind with its owner. A short
summary goes to stdout; kinds without an owner are printed in red as UNKNOWN.

Lines read (ANSI colour codes are removed first; a tracing prefix before the text is fine):
  ERROR rule32 <kind>: <detail> [at <file>:<line>, thread <name>, hit <n>...]     a hit logged in full (a kind may
                                                                                   hold ': '; see split_kind)
  ERROR invariant <kind>: ...                                                      the same for our own bookkeeping
  VKB_STRICT abort: ERROR rule32 <kind>: ...                                       VKB_STRICT=1 ended the run here
  ERROR rule32 <kind>: <n> hits so far (counted only)                              victory-hle, past the full hits
  rule-32 errors this window: <kind> (+<w>, <n> total); <kind> (+<w>, <n> total)  vkback's stats line
A kind's hit count is the highest number any of these gives (log.txt and vk.log hold copies of the same lines, so
counts are never added across files). First seen: the time of the last timestamped line before the kind's first
line in log.txt (the PE side's tracing lines carry UTC times), plus the present number when the detail names one.

Owners (AGENTS.md: anything known to be incorrect has an owner that names it by its searchable text): a
docs/TASKS.md item, a row of an extra owner file (--owners, e.g. a private queue), or an open issue
(--issues) that names the kind. Matching, on text with whitespace runs
collapsed to one space and compared case-insensitively:
  1. a quoted phrase ("...", “...” or `...`) in the owner text that equals the kind, or
  2. a quoted phrase that is the kind's leading part, at least 6 words and 40 characters long, ending at a word
     boundary of the kind, and not itself the full text of another kind of this run (a quote of a short kind such
     as "buffer view not on 4 bytes" never owns the longer "buffer view not on 4 bytes over ..."), or
  3. the full kind unquoted in the owner text (at least 4 words), not followed by more words or a "(": the text
     must end where the kind ends.
So quote the kind as the log prints it, or its first words when they are specific (matching rule 2), e.g.
  - "buffer view not on 4 bytes past its title memory (tail reads 0)": cause not looked at yet.
Owner names: the nearest heading above the quote (TASKS.md), the `- **row**` or `| n | row |` row (--owners files),
or `#<n> <title>` (issues).

--issues: public open issues from TheRifai/VKtory on git.disroot.org count as owners (title and body).
Use --repo OWNER/REPO with GH_TOKEN for a GitHub repository. The token goes into the request header only.
Exit code 0 (a report), or with --strict 3 when a kind has no owner. Stdlib only."""

import argparse
import http.client
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
FULL = re.compile(r"(VKB_STRICT abort: )?ERROR (rule32|invariant) (.+)$")
COUNTED = re.compile(r"^(.+?): (\d+) hits so far \(counted only\)")
HIT = re.compile(r"\[at [^\]]*?, hit (\d+)[;\]]")
SUMMARY = re.compile(r"rule-32 errors this window: (.*)$")
SUMMARY_ITEM = re.compile(r"(.+?) \(\+(\d+), (\d+) total\)(?:; |$)")
STAMP = re.compile(r"\b(\d{4}-\d\d-\d\d)T(\d\d):(\d\d):(\d\d(?:\.\d+)?)Z\b")
PRESENT = re.compile(r"\bpresent (\d+)\b")
QUOTE = re.compile(r'"([^"]{3,300})"|“([^”]{3,300})”|`([^`]{3,300})`')
VKB_PREFIX = re.compile(r": vkback(?: live)?: ")
PREFIXED_KINDS = ("vkback live: ", "umem: ", "audio DSP: ")


def norm(s):
    return " ".join(s.split()).lower()


class Kind:
    def __init__(self, text):
        self.text = text
        self.tag = None  # rule32 | invariant; None when only a stats line named it
        self.hits = 0
        self.first = None  # (order, file, line number, time or None, present or None)
        self.strict = False
        self.owners = []

    def seen(self, order, where, lineno, stamp, present):
        if self.first is None or order < self.first[0]:
            self.first = (order, where, lineno, stamp, present)


def split_kind(rest, known):
    """`<kind>: <detail>` -> kind. Kinds may hold ': ' themselves ("address 0 handed to the GPU: root view ..."), so:
    the longest kind a stats line named that is followed by ':'; else the text before vkback's detail
    prefix; else, for a kind starting with a known prefix (`PREFIXED_KINDS`), the text up to the next ': ';
    else the text up to the first ': '."""
    best = None
    for k in known:
        if rest.startswith(k + ":") and (best is None or len(k) > len(best)):
            best = k
    if best:
        return best
    parts = VKB_PREFIX.split(rest, maxsplit=1)
    if len(parts) == 2:
        return parts[0]
    for prefix in PREFIXED_KINDS:
        if rest.startswith(prefix):
            end = rest.find(": ", len(prefix))
            return rest[:end] if end >= 0 else rest.rstrip(":")
    return rest.split(": ", 1)[0].rstrip(":")


def parse(paths):
    """Returns ({kind text: Kind} in first-seen order, notes)."""
    kinds = {}
    notes = []
    texts = []
    for p in paths:
        try:
            with open(p, "rb") as f:
                texts.append((p, ANSI.sub("", f.read().decode("utf-8", "replace")).splitlines()))
        except OSError as e:
            notes.append(f"cannot read {p}: {e.strerror}")
    # Pass 1: the exact kind texts from the stats lines (they need no splitting at ': ').
    known = set()
    for _, lines in texts:
        for ln in lines:
            m = SUMMARY.search(ln)
            if m:
                for it in SUMMARY_ITEM.finditer(m.group(1)):
                    known.add(it.group(1))
    order = 0
    for p, lines in texts:
        stamp = None
        name = os.path.basename(p)
        for i, ln in enumerate(lines, 1):
            order += 1
            ts = STAMP.search(ln)
            if ts:
                stamp = f"{ts.group(1)} {ts.group(2)}:{ts.group(3)}:{ts.group(4)[:2]}"
            m = SUMMARY.search(ln)
            if m:
                for it in SUMMARY_ITEM.finditer(m.group(1)):
                    k = kinds.setdefault(it.group(1), Kind(it.group(1)))
                    k.hits = max(k.hits, int(it.group(3)))
                    # A stats line comes after the kind's first full line; it is only a fallback for "first seen".
                    k.seen(order + 10**9, name, i, stamp, None)
                continue
            m = FULL.search(ln)
            if not m:
                continue
            strict, tag, rest = m.group(1), m.group(2), m.group(3)
            c = COUNTED.match(rest)
            if c and not strict:
                text, n = c.group(1), int(c.group(2))
            else:
                text = split_kind(rest, known)
                h = HIT.search(rest)
                n = int(h.group(1)) if h else 1
            k = kinds.setdefault(text, Kind(text))
            k.tag = tag
            k.hits = max(k.hits, n)
            k.strict = k.strict or bool(strict)
            pm = PRESENT.search(rest)
            k.seen(order, name, i, stamp, int(pm.group(1)) if pm else None)
    return dict(sorted(kinds.items(), key=lambda kv: kv[1].first[0] if kv[1].first else 0)), notes


def first_seen_text(k, log_start):
    if not k.first:
        return "?"
    _, where, lineno, stamp, present = k.first
    parts = []
    if stamp:
        rel = ""
        if log_start:
            rel = f", +{seconds(stamp) - seconds(log_start):.0f} s"
        parts.append(f"{stamp[11:]} UTC{rel}")
    if present is not None:
        parts.append(f"present {present}")
    if not parts:
        parts.append(f"{where}:{lineno}")
    return ", ".join(parts)


def seconds(stamp):
    h, m, s = stamp[11:].split(":")
    return int(h) * 3600 + int(m) * 60 + float(s)


def log_start_of(paths):
    for p in paths:
        try:
            with open(p, "rb") as f:
                for raw in f:
                    ts = STAMP.search(ANSI.sub("", raw.decode("utf-8", "replace")))
                    if ts:
                        return f"{ts.group(1)} {ts.group(2)}:{ts.group(3)}:{ts.group(4)[:2]}"
        except OSError:
            pass
    return None


# ---------------------------------------------------------------- owners

HEADING = re.compile(r"^#{1,6}\s+(.*?)\s*#*\s*$")
ROW = re.compile(r"^\s*[-*]\s+\*\*([^*]+)\*\*")
TABLE_ROW = re.compile(r"^\|\s*[^|]*\|\s*([^|]+?)\s*\|")


def sections(text, label, rows=True):
    """Owner text cut into named parts: headings start one; with `rows`, each row (`- **name**`, `| n | name |`) is
    its own part under its heading (queue files; in TASKS.md the item is the heading, its bold bullets are fields)."""
    out = []
    head = None
    cur_name, cur = None, []

    def flush():
        if cur:
            out.append((cur_name or label, " ".join(cur)))

    for ln in text.splitlines():
        h = HEADING.match(ln)
        r = rows and ROW.match(ln)
        t = rows and TABLE_ROW.match(ln) if ln.startswith("|") and not re.match(r"^\|[\s|:-]+$", ln) else None
        if h:
            flush()
            head = h.group(1)
            cur_name, cur = f"{label}: {head}", [ln]
        elif r or t:
            flush()
            row = (r or t).group(1).strip()
            cur_name, cur = f"{label}: row {row}" + (f" (under {head})" if head else ""), [ln]
        else:
            cur.append(ln)
    flush()
    return out


def quotes(text):
    return [norm(next(g for g in m.groups() if g is not None)) for m in QUOTE.finditer(text)]


def owns(kind, section_text, all_kinds):
    """Rules 1-3 of the module doc."""
    k = norm(kind)
    others = {norm(x) for x in all_kinds} - {k}
    for q in quotes(section_text):
        if q == k:
            return True
        if (k.startswith(q) and len(q.split()) >= 6 and len(q) >= 40 and q not in others
                and (len(k) == len(q) or not k[len(q)].isalnum())):
            return True
    if len(k.split()) >= 4:
        t = norm(section_text)
        for m in re.finditer(re.escape(k), t):
            before = t[m.start() - 1] if m.start() else " "
            if before.isalnum():
                continue
            if not re.match(r"\s?[\w(]", t[m.end():m.end() + 2]):
                return True
    return False


def owner_parts(path, label=None, rows=True):
    with open(path, encoding="utf-8", errors="replace") as f:
        return sections(f.read(), label or os.path.basename(path), rows)


def issue_parts(repo, note):
    if repo is None:
        forge = "Forgejo"
        url = "https://git.disroot.org/api/v1/repos/TheRifai/VKtory/issues?state=open&type=issues&limit=50"
        accept = "application/json"
        tok = ""
    else:
        forge = "GitHub"
        tok = os.environ.get("GH_TOKEN", "").strip()
        if not tok:
            note("--issues: GH_TOKEN not set, open issues not checked")
            return []
        url = f"https://api.github.com/repos/{urllib.parse.quote(repo)}/issues?state=open&per_page=100"
        accept = "application/vnd.github+json"

    parts = []
    seen = set()
    malformed = 0
    endpoint = urllib.parse.urlsplit(url)
    try:
        while url:
            if urllib.parse.urlsplit(url)[:3] != endpoint[:3] or url in seen:
                raise ValueError("invalid pagination link")
            seen.add(url)
            req = urllib.request.Request(url, headers={"Accept": accept, "User-Agent": "loud-summary"})
            if tok:
                req.add_unredirected_header("Authorization", f"Bearer {tok}")
            with urllib.request.urlopen(req, timeout=15) as r:
                data = json.load(r)
                link = r.headers.get("Link", "")
            if not isinstance(data, list):
                raise ValueError("invalid issue list")
            for it in data:
                if not isinstance(it, dict):
                    malformed += 1
                    continue
                if it.get("pull_request") is not None or it.get("state", "open") != "open":
                    continue
                number, title, body = it.get("number"), it.get("title"), it.get("body")
                if type(number) is int and number > 0 and isinstance(title, str) and (
                    body is None or isinstance(body, str)
                ):
                    parts.append((f"issue #{number} {title}", f"{title}\n{body or ''}"))
                else:
                    malformed += 1
            m = re.search(r'<([^>]+)>;\s*rel="next"', link)
            url = urllib.parse.urljoin(url, m.group(1)) if m else None
    except (urllib.error.URLError, http.client.HTTPException, OSError, ValueError) as e:
        # Never print the request (it holds the token); the reason only.
        reason = getattr(e, "code", None) or getattr(e, "reason", None) or type(e).__name__
        note(f"--issues: could not read all open {forge} issues ({reason})")
    if malformed:
        note(f"--issues: skipped {malformed} malformed open issue record(s)")
    return parts


# ---------------------------------------------------------------- main

def main(argv=None):
    root = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("inputs", nargs="+", help="a run dir (its log.txt and vk.log) or log files")
    ap.add_argument("--tasks", default=os.path.join(root, "docs", "TASKS.md"),
                    help="TASKS.md to take owners from (default: docs/TASKS.md of this tree)")
    ap.add_argument("--owners", action="append", default=[], help="more owner files (rows count as owners)")
    ap.add_argument("--issues", action="store_true", help="open project issues on git.disroot.org count as owners")
    ap.add_argument("--repo", help="use this GitHub repository for --issues (OWNER/REPO, needs GH_TOKEN)")
    ap.add_argument("--out", help="where loud.txt goes (default: <run dir>/loud.txt)")
    ap.add_argument("--strict", action="store_true", help="exit 3 when a kind has no owner")
    ap.add_argument("--color", choices=("auto", "always", "never"), default="auto")
    a = ap.parse_args(argv)

    notes = []
    note = notes.append
    paths, run_dir = [], None
    for x in a.inputs:
        if os.path.isdir(x):
            run_dir = run_dir or x
            found = [os.path.join(x, n) for n in ("log.txt", "vk.log") if os.path.isfile(os.path.join(x, n))]
            if not found:
                note(f"no log.txt or vk.log in {x}")
            paths += found
        else:
            paths.append(x)
    run_dir = run_dir or (os.path.dirname(os.path.abspath(paths[0])) if paths else ".")
    # log.txt first: its tracing lines carry the times, so a kind's first line there gives the first-seen time.
    paths.sort(key=lambda p: os.path.basename(p) != "log.txt")
    kinds, pn = parse(paths)
    notes += pn
    log_start = log_start_of([p for p in paths if os.path.basename(p) == "log.txt"])

    parts = []
    if os.path.isfile(a.tasks):
        parts += owner_parts(a.tasks, "TASKS.md", rows=False)
    else:
        note(f"no TASKS.md at {a.tasks}: no TASKS owners")
    for o in a.owners:
        if os.path.isfile(o):
            parts += owner_parts(o)
        else:
            note(f"no owner file {o}")
    if a.issues and kinds:
        parts += issue_parts(a.repo, note)

    for k in kinds.values():
        k.owners = [name for name, text in parts if owns(k.text, text, kinds)]
    unknown = [k for k in kinds.values() if not k.owners]

    out = a.out or os.path.join(run_dir, "loud.txt")
    lines = [f"loud errors (rule32 / invariant): {', '.join(os.path.basename(p) for p in paths) or 'no logs'}"]
    if not kinds:
        lines.append("none")
    else:
        lines.append(f"{'hits':>8}  {'tag':<9}  first seen / kind")
        for k in kinds.values():
            tag = (k.tag or "?") + ("!" if k.strict else "")
            lines.append(f"{k.hits:>8}  {tag:<9}  {first_seen_text(k, log_start)}: {k.text}")
        if any(k.strict for k in kinds.values()):
            lines.append("  (! = VKB_STRICT abort: the run ended on this kind)")
        lines.append("")
        lines.append("owners (TASKS.md items, owner file rows, open issues naming the kind):")
        for k in kinds.values():
            lines.append(f"  {'UNKNOWN' if not k.owners else 'known  '}  {k.text}")
            for o in k.owners:
                lines.append(f"             <- {o}")
    lines += [f"note: {n}" for n in notes]
    try:
        with open(out, "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
    except OSError as e:
        note(f"cannot write {out}: {e.strerror}")

    color = a.color == "always" or (a.color == "auto" and sys.stdout.isatty() and os.environ.get("NO_COLOR") is None)
    red, bold, off = ("\x1b[1;31m", "\x1b[1m", "\x1b[0m") if color else ("", "", "")
    if not kinds:
        print(f"loud: no loud errors ({out})")
    else:
        print(f"{bold}loud: {len(kinds)} kind(s), {sum(k.hits for k in kinds.values())} hit(s), "
              f"{len(unknown)} without an owner{off} ({out})")
        for k in kinds.values():
            if k.owners:
                print(f"  known   {k.hits:>7}  {k.text}  <- {k.owners[0]}" + (f" (+{len(k.owners) - 1})" if len(k.owners) > 1 else ""))
        for k in unknown:
            print(f"{red}  UNKNOWN {k.hits:>7}  {k.text}  no owner: open an issue / tell the coordinator{off}")
    for n in notes:
        print(f"  note: {n}")
    return 3 if (a.strict and unknown) else 0


if __name__ == "__main__":
    sys.exit(main())
