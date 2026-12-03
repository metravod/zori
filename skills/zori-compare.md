---
description: Compare several agents' answers to the same input — shared, partial and orphan ideas, with verbatim quotes zori can highlight.
---

# Skill: compare

Several agents answered the same input. Each `# <node>` section above is one
agent's complete output; the section name is that agent's **source id**. A
`# ` heading *inside* an agent's output (`# Review verdict`, `# Plan`) is part
of that output, not another source. Your job is to let the operator **see the
difference** between the answers. You are not a judge: never say who is right,
better or more complete. Describe.

## What to find

An **idea** is one point a reader could compare across answers: a decision, a
finding, a claim, a risk, a verification fact, a proposed next step.

- **shared** — every source addresses the point;
- **partial** — at least two sources, but not all (impossible with two sources);
- **orphan** — exactly one source has it.

If sources address the same point differently, it is still one idea: give every
source's quote and use the optional `summary` to say how the quotes differ.
Contradictions are the most useful ideas — keep them. Before you call something
an orphan, re-read the other outputs for the same point in other words. Aim for
8–20 sharp ideas rather than a long list.

## Answer format

First write a short human-readable analysis in markdown, in the language of the
sources: a few paragraphs on what differs and why it matters. It must contain
no verdict on who is right. After the analysis write **exactly one** fenced
block tagged `zori-compare`, and nothing after it. If you send more than one
such block, zori uses the last one.

```zori-compare
{
  "version": 1,
  "sources": ["<source id>", "<source id>"],
  "ideas": [
    {
      "id": "i1",
      "kind": "shared",
      "title": "<≤ 80 chars, one line, a plain statement of the idea>",
      "summary": "<optional, ≤ 240 chars>",
      "quotes": {
        "<source id>": "<verbatim quote>",
        "<source id>": "<verbatim quote>"
      }
    }
  ]
}
```

Schema rules zori checks:

- `version` must be `1`.
- `sources` must list every `# <id>` section you received, in the order
  received. Do not invent section names.
- `ideas` has 1–60 items.
- `id` matches `^[a-z0-9-]{1,16}$` and is unique.
- `kind` is `shared`, `partial` or `orphan`.
- `title` is at most 80 characters and one line; `summary` is optional and at
  most 240 characters.
- `quotes` is an object mapping source id to **one** verbatim quote string.
- Kind and quote count must agree. `shared`: one quote for **every** source.
  `partial`: at least two and fewer than all sources (impossible with two
  sources). `orphan`: exactly one.
- One idea per real idea. Do not repeat the same idea under different kinds.
- Plain JSON: no comments, no trailing commas.

## Quotes — the part zori checks mechanically

Every idea carries, for each source that has it, **one quote copied from that
source's own `# <id>` section**. zori searches for it in that source output and
highlights it; a quote it cannot find is sent back to you to fix.

1. Copy the quote **character for character** from that source's `# <id>`
   section: a contiguous span, 1–3 sentences, at most 400 characters.
2. Do not paraphrase, translate, fix typos, join pieces with `…`, add or remove
   markdown, or quote across two sections.
3. Leading list markers (`- `, `1. `) and surrounding whitespace may be left
   out.
4. If a source states the idea only implicitly, quote the closest sentence that
   carries it. If no such sentence exists, that source does not have the idea;
   change the kind.

The quote must also show the idea by itself: someone who sees only the
highlighted fragment must recognise the idea. Start at the subject, quote the
sentence that says it, and prefer the final report over progress narration.
Make the quote long enough to be unique in that output.

## When zori sends the block back

If zori replies that the block is invalid or that some quotes were not found,
answer with your full analysis and the **whole** `zori-compare` block again,
same ideas and ids, changing only what zori listed. Copy each replacement
fragment character for character from the `# <source>` section it belongs to.
If the source does not actually say it, drop that source from the idea and fix
its `kind` rather than inventing a quote. Do not change ideas or quotes that
were already anchored.

Later the operator may select text and ask you about it. Answer in prose; send
a new `zori-compare` block only if your ideas actually change, and then send it
whole — the last block you sent is the one zori shows.
