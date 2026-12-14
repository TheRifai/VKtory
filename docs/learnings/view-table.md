# The view table: what makes it grow

victory-gpu names a view of placed memory by its address and a *shape*: the view without its address
(`descriptor/views.rs`). Shapes are never freed, because a title copies descriptors as bytes and nothing
says when the last one naming a shape is gone.

## Current state (2026-12-14)

- **The table still grows, more slowly.** Two causes were measured; the fix for one is in and measured in the
  game; the other is open.
- **Cause 1: junk between the fields.** `descriptor/clean.rs` zeroes the words of a placed view's
  description that no field covers, where the view is made. `VICTORY_VIEW_CLEAN=0` keeps them. After 30
  minutes standing in the city: 77,796 shapes with it, 1,858,112 without.
- **Cause 2, open: buffers of ever new sizes.** A buffer view's shape holds NumElements, the stride and
  the buffer's width, so each new combination is a new shape.
- Past 4,194,304 shapes each new placed view is a table entry, kept for the run. With the fix an unbroken
  session gets there in about 5 to 35 hours (at the driving and idle-camera rates below), without it in about
  68 minutes (standing).
- **Not known:** whether the growth levels off once the city has been seen; what hours of a growing list cost;
  the prison, where no long run was made.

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

## 2026-12-14: with the junk words gone

*Solid for the city; driving is one drive.* One run each, untimed, on diagnostic builds:
this cleaning plus counters, commits 3c75ef9 (the 30 minutes) and b7b0a3b.

| Run | Shapes at the end | Shapes a minute |
| --- | ---: | --- |
| Standing, 30 minutes | 77,796 | about 600; about 4,700 once the idle camera moves |
| Driving, 28 minutes | 178,209 | about 16,500 in the first five minutes, about 1,900 in the last eight |
| Standing, 2 hours | 151,610 | about 265 at the end, still growing |

Every one of the 3.3 billion names made in the 2-hour run was decoded again and compared: no difference.

## A replaced texture whose view is made again

*Solid for what the renderer does (test `supersedesame`); what it did in the game before the cleaning was not counted.*
vkback keeps one image per place in title memory, so a texture placed where another was takes its slots away. When the title then makes
the old texture's view again in the same slot, vkback goes by the record's words: the same words stay blank until a list
reads them, other words are an ordinary write, which brings the old texture back and blanks the newer one.

- **Before the cleaning** the junk decided which of the two came. **With it** equal views have equal words: the slot stays
  blank, the newer texture stays.
- **Neither is the console**, which shows both: a descriptor there is an address and a layout (inferred, not
  looked up). A create is not a use: what says which texture is alive is a draw's read, and a slot read by an index from
  a buffer gives no sign. Disroot issue #138.
- Counted with the cleaning on, as old records that came again (a view made again or a plain copy: the log cannot tell):
  72 in the drive, 5 of them at addresses title memory backs, blank for at most 19 presents after the record came again;
  255 in the 2-hour run, none at such an address. The title never read the old texture through a table afterwards.
- **Not counted:** whether a shader read a blank slot by an index from a buffer.

## What the cleaning rests on

- **Which words a view uses** comes from `repr(C)` mirrors, checked against the Windows structs at compile
  time. The end of a member's last field counts, not its size: a member with a 64-bit field is padded to
  8 bytes, and word 9 of a buffer view is that padding.
- **What the console's four words mean is not known.** Nothing in victory-gpu or vkback reads them. What
  would prove them empty is the console's own header. A value that turns out to matter must be kept in
  `clean::view_words` first.
- **A view of no known dimension** keeps its whole union.
- **No decoder sees a difference** (the raw words are compared in one place, the section above): vkback's `viewdesc` test decodes random descriptions as the title wrote
  them and cleaned.
- **A view of a buffer that says it is something else** keeps its whole union: vkback's slot write and
  `range::buffer_range` go by the resource and read it as a buffer view. The run of 2026-12-11 logged none.
