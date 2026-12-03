---
description: Compare several agents' answers to the same input — what they share, what only some have, what only one had — with verbatim quotes zori can highlight.
---

# Skill: compare

Several agents answered the same input. Each `# <node>` section above is one
agent's complete output; the section name is that agent's **source id**. A
`# ` heading *inside* an agent's output (`# Review verdict`, `# Plan`) is part
of that output, not another source. Your
job is to let the operator **see the difference** between the answers. You are
not a judge: never say who is right, better or more complete. Describe.

## What to find

An **idea** is one point a reader could compare across answers: a decision, a
finding, a claim, a risk, a verification fact, a proposed next step.

- **shared** — every source addresses the point;
- **partial** — at least two sources, but not all (impossible with two sources);
- **orphan** — exactly one source has it.

If sources address the same point **differently** (stdin vs argument, "passed"
vs "never ran"), it is still one idea: give every source's quote and say how
they differ in `note`. Contradictions are the most useful ideas — keep them.

Before you call something an orphan, re-read the other outputs for the same
point in other words. Fold boilerplate that the input itself demanded ("did not
push", "ran the gate") into at most one idea, unless the sources differ on it.

Aim for 8–20 ideas. Fewer, sharper ideas beat a long list.

## Quotes — the part zori checks mechanically

Every idea carries, for each source that has it, **one quote copied from that
source's own section**. zori searches for it in that output and highlights it;
a quote it cannot find is sent back to you to fix.

1. **Copy, never retype.** The quote is a contiguous piece of the source text,
   character for character: same words, same language, same punctuation, same
   backticks and `**`. Do not translate, fix typos, expand abbreviations,
   change quotes or dashes, or "clean up" markdown.
2. **One line, one span.** Never cross a line break, a list item, a table cell
   or a code-block line. No `...` / `…` to join two pieces — pick the one piece
   that shows the idea.
3. **4–25 words.** Long enough to be unique in that output (if the phrase
   appears twice, e.g. in a progress note and in the final report, extend it
   or quote the final report), short enough to be one clause.
4. **The quote shows the idea by itself.** Someone who sees only the highlighted
   fragment must recognise the idea. Quote the sentence that says it, not a
   neighbouring one. Start at the subject: no leading "it", "this", "that"
   whose referent is outside the quote, and not a bare file name or link.
5. **Only that source.** Never quote the input, another source's section, a
   `# Skill` section, or your own analysis. Prefer the final report over
   "I'll now…" progress narration.
6. **Valid JSON string.** Escape `"` as `\"` and `\` as `\\`. Prefer fragments
   without double quotes when an equally good one exists.

## Answer format

First a short human-readable analysis in the language of the sources (a few
paragraphs: the main differences in approach and outcome, then anything
surprising). Then **exactly one** fenced block tagged `zori-compare` with JSON,
and nothing after it:

```zori-compare
{
  "sources": ["<source id>", "<source id>"],
  "ideas": [
    {
      "id": "i1",
      "kind": "shared",
      "title": "<≤ 60 chars, names the point>",
      "note": "<optional, ≤ 160 chars: how the sources differ on it>",
      "quotes": {
        "<source id>": "<verbatim quote>",
        "<source id>": "<verbatim quote>"
      }
    }
  ]
}
```

- `sources` lists every `# <node>` section, in order.
- `quotes` has one key per source that has the idea; `kind` must match it
  (all sources → `shared`, one → `orphan`, otherwise `partial`).
- `id`s are `i1`, `i2`, … in order: shared first, then partial, then orphans
  grouped by source in `sources` order.
- Plain JSON: no comments, no trailing commas.

## When zori sends quotes back

If zori replies that some quotes were not found, answer with the **whole**
`zori-compare` block again, same ideas and ids, changing only the listed
quotes: copy a fragment that really is in that source's section (zori shows the
closest text it found — use it only if it says the same thing). If the source
does not actually say it, drop that source from the idea (and fix its `kind`)
rather than inventing a quote. No new analysis is needed in that reply.

Later the operator may select text and ask you about it. Answer in prose; send
a new `zori-compare` block only if your ideas actually change, and then send it
whole — the last block you sent is the one zori shows.
