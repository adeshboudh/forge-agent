# forge: brand

## The idea

A prompt is where you talk to an agent. A forge is where raw things are struck into shape. The mark is both:

- a **chevron** `›`, the prompt, mitred like a bar of struck metal;
- a **spark**, thrown off where it was struck. This is also the mascot, **Spark**;
- an **ingot** in the cursor's place: the thing being made.

It is a prompt line you could type (`›_`), so it works in a terminal, a favicon, a README and a sticker, in one colour or in full colour.

## Files

| File | Use |
|---|---|
| `mark.svg` | The logo. Default, on dark or light. |
| `mark-mono.svg` | One colour (`currentColor`): docs, stamps, engraving, dark mode on anything. |
| `icon.svg` | App, GitHub avatar, favicon source. Dark rounded square. |
| `lockup.svg` | Mark and the word `forge`. Headers. |
| `spark.svg` | The mascot, for friendly moments (empty states, errors, release notes). |
| `banner.txt` | Text-art for the terminal. |

## Colour

| Name | Hex | Use |
|---|---|---|
| Ember | `#ff6b1a` | Primary. The chevron, links, the working state. |
| Glow | `#ffb347` | The spark in the logo, gradients, the ingot's top. Visible on dark and on light, which hot white is not. |
| Hot white | `#ffe9c7` | The mascot Spark, on dark backgrounds only. Never pure white. |
| Charcoal | `#16181f` | Backgrounds. |
| Steel | `#e8ecf5` | Text on charcoal. |
| Ash | `#9aa3b8` | Secondary text. |

Terminal (ANSI 256): Ember = 202, Glow = 215, Hot white = 230, Ash = 103.

## Rules

1. Clear space around the mark: at least the width of the chevron's stroke.
2. Minimum size 16 px. Below 24 px use `mark-mono.svg` or `icon.svg`.
3. Do not rotate, outline, add shadows, or recolour the chevron. Orange chevron or one flat colour, nothing between.
4. The wordmark is lowercase, always: `forge`. Never `Forge` or `FORGE` in the logo (prose may capitalise at the start of a sentence).
5. Spark is the only mascot. It has two eyes and nothing else. Do not give it arms.

## Spark's moods (terminal glyphs)

| State | Glyph | Meaning |
|---|---|---|
| ready | `✦` | idle, waiting for you |
| working | `✧` (animates `✦ ✧`) | the agent is running |
| asking | `✦!` | a command waits for your answer |
| failed | `✧×` | a run ended in error |

The glyphs are in Unicode's Dingbats block and render in every current terminal font. They are the only emoji-free marks in use, which is deliberate: they never turn into a coloured picture.

## Where it should appear

README header, GitHub avatar and social preview, `forge --version` and the chat header (the glyph), the Windows installer, release notes, and the docs.
