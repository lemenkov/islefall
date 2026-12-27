# The original's campaign scenarios

NetStorm shipped no map files for ordinary battles: the game made each
battlefield up (geyser islands "appear at the opening of each battle, and
more will be generated throughout"). The campaign's 32 missions, though,
are fixed starting positions stored as `*.fort` files inside
`netstorm.tarc`, next to the `*.english` mission texts that name them
(`loadFort = "CaptureThePriest"`) and carry each player's start money and
technologies.

Islefall reads these at run time from the installation and never copies
them: `ISLEFALL_MAP=capturethepriest` loads the tutorial straight from the
archive, and `ISLEFALL_MAP_EXPORT=file.toml` writes what was loaded as one
of our own map files, for looking at or tuning. Keep such exports out of
the repository (`data/maps/campaign/` is ignored for that purpose); they
are the original's data in another shape.

## The format, as far as it is read

Nothing documents `.fort`; the layout below was found by comparing the 32
files with their mission texts. `fortdump list` and `fortdump show <name>`
print what the parser sees.

A file is `F`, a byte, the format version (8 to 16), four bytes, a `u16`
name length and the name, then a stream of chunks, each a little-endian
`u16` length (counting itself) and its payload. In order:

- a chunk of pointers and counts saved as they sat in memory;
- two empty chunks;
- the **world table**: a kind byte, then 256 records `c` (0x63), a `u16`
  item count and the items. Records are the 16 x 16-cell blocks of a
  256 x 256-cell world in row-major order. An item is a cell byte
  (`column << 4 | row` inside the block), a type code and a payload whose
  length depends on the code. Here live the geyser islands (nine ground
  cells 0x9d and a geyser 0x7a at the bottom-right), extra islands, bridge
  cells (0xfb to 0xfe, the payload a tile mask) and any structure on them;
- a chunk of twenty six-byte objects: tag 3 objects and, one per player
  fortress, tag 9;
- a large chunk that is the same in every file (a registry with the type
  names showing through, not decoded);
- a tech table, `count` then (code, value, 1, 0xff) entries, three empty
  chunks, and one chunk per object: a bare kind byte for tag 3, and for a
  **fortress** the player's structures as `c` records over a canvas of
  16 x 16 blocks two blocks wide, top-left block first, trailing empty
  blocks left out.

Payload lengths: 3 for the Temple (0x9e: a byte with the top bit set for
the seat the file was saved from, the player number, 0), 4 for altars
(0x7b to 0x7d: the player number and `01 85 00`), 3 for Workshops (0x55
to 0x58: level, player, 0), 2 for 0x4f, 0x5c, 0x6f, 0x81, 0x83, 0x85,
0x87, 0x89, 0x8c, 0x8d, 0x8e, 0x92, 0x9c, 0xa5 and 0xce, otherwise 1. With
these every chunk of the 32 files parses to its own length. 0xce occurs
once, in `runforit`, whose enemy alone knows the Rain Balloon, and is read
as one; 0xa5 occurs once, inside the Temple of `breakingthrough`, and is
left out, for nothing says what it is.

What the file does **not** hold: a fortress's ground shape and its place
in the world. The original drew every fortress on the same island and put
it where the player's seat was. Islefall seats the fortresses on a ring
round the world table's islands (`[fort].ring_margin`), the file's own
player at the top (the one with the marked Temple, or number 1 where none
is: `breakingthrough` gives the player no Temple; a fortress holding
nothing but a High Priest is a seat nobody took and is left out), and makes each an island of 3 x 3 pieces shaped round
its buildings (`[generate]`). So the buildings stand as the designer left
them, on ground of our own.

## Type codes

Codes are numbers of the original's type registry, which the files do
not spell out. `[fort].codes` and `[fort].units` in `rules.toml` name
them; the names were read off the missions themselves (the six Sun Disc
Throwers of Tactical Combat are 0x47, its Sun Cannons 0x80, Raw Power's
Sun Barricade posts 0x88, its Whirlibases 0x48, the Wind Generators of
Bow Rushing 0x4b, ...) and the less-attested ones are guesses to correct
when a scenario looks wrong. A player's theme is read from the altar code
(0x7c Rain, 0x7d Thunder) or the mission's tech list, the seat player's
from `[fort].human_theme` (the tutorials say a Wind Temple). The Temple
type per theme is `[fort].temples`; the data has no Sun vortex, so the
Sun's is the Residence.

Where the original stacked buildings (its Temple rose from the altar,
Capture The Priest's Workshop sits on its Temple), the map loader nudges
a building to the nearest free cell and says so in the log. The player's
Temple in `breakingthrough` stands on a bridge in mid-sky; ours cannot, and
is put on free ground in its owner's fortress.

## Missions and the campaign

A scenario is only the board. The mission that plays on it is a text
file in the same archive, `<name>.english`: a `[Header]` of `key = value`
lines (`loadFort`, `myStartMoney`, `myTech`, `aiTech`, `ai2StartMoney`
and so on, `title`), then pages in a small markup, sections named by a
letter, an optional number and a full stop (`[A.]`, `[A1.]`, `[B.]`),
with `$Button=label,action,arg` lines (`Tell` opens a page, `DoNothing`
closes the text, `MissionBegin` starts a mission, `LeaveBattle` leaves),
and result sections tagged `[Succeeded]` or `[Failed]` together with
what decided it (`[Succeeded][BadTeamDead]`). The chapters are menus,
`offical<N>.english`, listing missions in order as
`$Checked=label,MissionBegin,mission,...`; a second digit picks the
difficulty (none easy, `1` normal, `2` hard). `fortdump campaign` prints
the chapters, the missions and the scenario each plays on;
`crates/islefall-data/src/mission.rs` and `campaign.rs` read them.

What the header asks of the engine, as far as Islefall honours it: the
player is number 1 and `aiN...` keys are the other seats. `aiNAllyList`
(and `aiAllyList` for every computer player) names the numbers a seat is
allied with, both ways: allies are not shot at, not captured, keep
their bridges, and win together once no enemy stands (`[BadTeamDead]`).
`aiNEnemy` is the seat an opponent goes for; without it, the nearest
altar of anyone it is not allied with. `aiNTimeBetweenMoves` is the
seconds between its moves, `aiNStartMoney` its Storm Power, `aiNTech`
its Knowledge, `aiNName` the name on its island. `aiOff` leaves the seat
with no computer player at all, and `aiNoTemple` takes its Temple out of
the layout while its other buildings stand. `aiCollectors` caps how many
of its Transports harvest, `aiNGeyserAttachments` makes it bridge to that
many geysers first, `aiNBridgeDrawRate` lays one bridge piece every so
many moves, and `aiNMoneyRechargeRate` gives it Storm Power without
harvesting (see `RULES.md`). `aiNAbility` switches habits off with `!`;
the names and what each does are listed there too. `aiNColor` picks the
seat's emblem (`fringe.colour_frames`), the seats without one taking the
colours left. `moreGeysers = 1` lets geyser islands rise during play; a
mission that does not say is read as 0, though one file's comment ("dont
add anymore geysers") hints that the original's default was the other way. `myProd` starts the
player's Workshop queue with a type. `denySalvage`, `denyAscend` and
`allowAnyCapture` gate salvaging, raising the Altar, and capturing an
ally's priest (who, carried to your island, is set free). Tutorial Two
sets `denySalvage` while its text tells the player to salvage, so a page
that explicitly says it continues after salvaging lifts that gate.
`techAllowed = "deny;all;allow;a;b"` limits what may be placed. `[Init]`
may carry `<$ViewSpot,(x`x`y)>`, where the view opens.

The text's triggers: a section `[@120]` is shown 120 seconds into play;
`[AiNTempleDead]`, `[AiNTempleHalf]`, `[AiNPriestCaptured]`,
`[AiNPriestSaved]` and `[AiNPriestDead]` are shown when that happens to
seat N, and one carrying `[Succeeded]` or `[Failed]` as well decides
the mission instead.

The lessons add their own step machine, keyed by `tutorialNumber`. A page
that says "The tutorial will continue when..." turns itself once the
simulation reports the step: three bridge pieces for "a few", a bridge
touching the Geyser's island, a crystal brought home, a Temple, Workshop
or Altar newly built, a type put into production, a priest stunned,
captured or sacrificed, a hostile shot landing on the Stone Tower, or a
click on the named Temple or Whirlibase. `crates/islefall/src/lessons.rs`
holds the table; the page's buttons still work. The first lesson's
scrolling page waits for `F4`, which takes you home while it is on show
(and switches the generated art at any other time).

Beside its pages a lesson has corrections, remarks that leave the lesson
where it was: `[NoBridgeYet]` when a bridge piece is picked up while the
page is about scrolling, `[NotFactory]` when the Temple is clicked where
the Workshop is wanted, and `[VortexDestroyed]` and `[FactoryDestroyed]`
when the player's own Temple or Workshop falls, in any mission that has
the section. When the original showed each is inferred from its name and
text. `[NotVortex]` repeats `[NotFactory]` word for word and is not used.

Not honoured yet: `aiNSalvageChance` and `aiNStuffRefreshRate`, whose
meaning no text explains.
