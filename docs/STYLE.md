# House style

The public pages follow the front-page style: a centred title, a short purpose, a TOC, `▍` sections,
`◆` subsections, tables, GitHub alerts, and a small footer. The content — every number, caveat and
link — is unchanged by the style.

## Page skeleton

```md
<div align="center">

# Title

### One line that says what this page is for

*Open numbers. Open lab notebook. No hype.*

<br>

[**Section**](#-section) &ensp;·&ensp;
[**Another**](#-another)

</div>

<br>

---

## ▍ Section

### ◆ Subsection

Text.

---

<div align="center">

*wine-city · measured, not promised*

</div>
```

## Rules

- **Never change a number, a claim, a caveat, a link, a table row or a code block** while formatting.
  If a claim looks unsupported, leave it and note it in the report; do not invent a new one.
- Section headings are `## ▍ Name`; subsections are `### ◆ Name`. Do not use emoji beyond these.
- A `---` separates the header and each top-level section.
- Use tables for comparisons, `> [!NOTE]`, `> [!WARNING]`, `> [!TIP]` for asides; do not overuse them.
- The TOC links use the GitHub anchors of the `## ▍` headings: lower-case, spaces to hyphens, the
  `▍` becomes a leading hyphen (`## ▍ Status at a glance` → `#-status-at-a-glance`).
- The footer is the same on every page: `*wine-city · measured, not promised*`.
- No screenshots or media of the game, no game files, no executables.
- Upstream documents keep their original wording; they get the centred title and a
  `> [!NOTE] Upstream document — kept in its original wording.` banner, not a rewrite.

## What not to do

- Do not reflow a table into prose or prose into a table.
- Do not drop the measurement conditions (machine, scene, draw count, resolution).
- Do not turn a `rejected` lever into a suggestion.
- Do not add badges, logos, or marketing claims.
