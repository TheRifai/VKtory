# The view table: what makes it grow

victory-gpu names a view of placed memory by its address and a *shape*: the view without its address
(`descriptor/views.rs`). Shapes are never freed, because a title copies descriptors as bytes and nothing
says when the last one naming a shape is gone.

## Current state (2026-12-14)

- **The table still grows.** Two causes were measured; a fix for one is in, not yet confirmed in the game;
  the other is open.
- **Cause 1: junk between the fields.** `descriptor/clean.rs` zeroes the words of a placed view's
  description that no field covers, where the view is made. `VICTORY_VIEW_CLEAN=0` keeps them. Only unit
  tests so far.
- **Cause 2, open: buffers of ever new sizes.** A buffer view's shape holds NumElements, the stride and
  the buffer's width, so each new combination is a new shape.
- Past 4,194,304 shapes each new placed view is a table entry, kept for the run.

## 2026-12-11: which words make new shapes

*Solid for the standing city; not measured while driving or in the prison.* Run: 30 minutes standing in the
city, untimed, counters on every new shape, commit ed553fd plus a diagnostic.

| Minute | Shapes | Without the junk words (counted beside the real table) |
| ---: | ---: | ---: |
| 4.8 | 107,075 | 27,047 |
| 17.8 | 354,454 | 34,561 |
| 25.0 | 1,254,411 | 70,515 |
| 29.7 | 1,858,112 | 84,027 |

- 97 % of the new shapes were shader views of buffers.
- **Junk:** the padding before a shader view's union (word 3 of the description), the words after the last
  field of the view's dimension (word 9 of a buffer view), and the console's four words after the address.
  Their values repeat what a stack held (0x6fff, 0xc, 0xffff).
- **Real fields:** NumElements, the stride and the buffer's width, and FirstElement of unordered views.
- The second column counts what the table would have held; the fix's own run is not in this table.

## What the cleaning rests on

- **Which words a view uses** comes from `repr(C)` mirrors, checked against the Windows structs at compile
  time. The end of a member's last field counts, not its size: a member with a 64-bit field is padded to
  8 bytes, and word 9 of a buffer view is that padding.
- **What the console's four words mean is not known.** Nothing in victory-gpu or vkback reads them. What
  would prove them empty is the console's own header. A value that turns out to matter must be kept in
  `clean::view_words` first.
- **A view of no known dimension** keeps its whole union.
- **No reader sees a difference:** vkback's `viewdesc` test decodes random descriptions as the title wrote
  them and cleaned.
- **A view of a buffer that says it is something else** keeps its whole union: vkback's slot write and
  `range::buffer_range` go by the resource and read it as a buffer view. The run above logged none.
