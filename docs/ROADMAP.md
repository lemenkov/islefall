# Roadmap

Where Islefall stands and where it goes next. The rules a feature follows
are in `RULES.md`; how to change them is in `MODDING.md`; the network
design is in `NETWORK.md`. Dates are when the work landed.

## What works (December 2026)

**Data.** Every original file the game needs is read at run time from a
NetStorm installation: the sprite cache and palettes, the `netstorm.tarc`
archive with its type definitions, the island tile set, the bridge
tiles, the sounds, and the campaign scenarios (`.fort`). Nothing from the
game is in the repository.

**Rules.** The simulation is deterministic and data-driven: numbers in
`data/rules.toml`, decisions in Rhai hooks, every file overridable from
a data directory. Modelled after the manual: islands, bridge pieces with
attachment, cracking, hardening and crumbling, Edge Farms; ownership,
neutral islands and Outposts; Storm Power, geysers and harvesting by
walkers and flyers; Energy from Temples and Generators; Workshops,
production, the Unit Rate and the stream that builds shells; shooters,
cannons, turrets, air attack bases and their attackers, barricades, the
Cloud Floater's dodge; priests, stunning, capture, sacrifice, Knowledge
by choice, Altar levels and Rank; Obelisks and all the Spells, Summons
included; computer opponents that capture and sacrifice priests,
bridge, drop and harvest, answer guns and aerial attackers, raise Air
Attack Bases and build up from a bare fortress, with the mission's own limits on collectors,
geyser attachments, Storm Power recharge, bridge pace and abilities.

**Game.** A start screen chooses the NetStorm and data folders and the
campaign, a map from a list of all there are, or an online game, checking
them before play. Bevy renders
the original's art with its undersides, turrets, projectiles, effects,
the priests' shields, floats and chants, the Nimbians about the Temples,
sounds and sky; the sidebar follows the original's Production window; the
controls follow the original's pick-up and drop. Snapshots save and load;
replays record every command.

**Network.** Lockstep over a relay server with hash checks, a lobby, and
rejoining a running game under the same name.

**Campaign.** The chapters and missions are read from the archive; a
mission loads its scenario with the money, Knowledge and production its
header grants, gives the computer players the habits that header names,
opens on its briefing, turns its pages (the tutorials when the player
does the step), judges the end by the High Priests and offers the next
mission, remembering what is done.

**Project.** Apache-2.0 code, CC-BY-4.0 content, REUSE-compliant, an
emblem, and over a hundred and fifty tests across the crates.

## Next

In the order that changes the game most.

1. **Play-test against the original.** Sit down with both games and list
   what feels different: pacing, reach, damage, the AI's habits. Most of
   the figures marked "guess" in `RULES.md` (spell damage, heal range,
   explosion radius, upgrade cost, refresh times) can only be set this
   way. Every finding becomes a rules change, not a code change.
2. **The campaign's scripting.** The flow, alliances, the timed
   sections, the goals other than the enemy priests (a priest saved or
   slain, a Temple halved or destroyed), the opponents' pace and
   targets, their collectors, geyser attachments, Storm Power recharge,
   bridge pace and ability switches, `aiOff`, `aiNoTemple`, `myProd`,
   `techAllowed`, `denySalvage` and `denyAscend` are in (see
   `FORT.md`). So are the tutorials' step triggers and correction pages, all the
   `aiAbility` names, `moreGeysers` and the seats' colours, and a new
   mission is loaded in place. What is left is `aiSalvageChance` and
   `stuffRefreshRate`, whose meaning no text explains, and a play-test:
   what the abilities do is read out of their names alone.
3. **Late joining.** A player may only come back under a name that
   left. Joining a running game as a new player needs a free slot, a
   home island and Storm Power for them.
4. **Packaging.** A desktop file with the emblem (Wayland shows no
   window icon without one) and a release build workflow. Continuous
   integration already runs the tests, `reuse lint`, formatting and
   clippy on every push.
5. **Art of our own.** `crates/islefall-art` generates an island's
   underside, its ground and rim, and the bridges from a seed. All passed
   beside the original and are the default (`fringe.generated`,
   `generated_ground`, `generated_rims` and `generated_bridges`; `F4`,
   `F3` and `F8` switch back to the original's art in the game; see
   `ART.md`). Step by step: each new piece stays an
   option until it passes. Islets and explosions were compared and did
   not pass (`F7`, `F6`): the explosion lacks the original's
   spectacular cloud of fire, and the islets do not look good enough.
   They stay off until they are redone; the construction cloud may follow.

## Open questions about the original

Facts we could not settle from the data or the manual. A play-test or
a reader who remembers the game can answer them.

- Whether `yuckWalk` blocks walking or merely deters it.
- What `mayDropOnIsle` means exactly.
- The real bridge piece catalogue: Islefall makes its pieces up.
- Explosion radius and damage; `damageEffect` is always 1 in the data
  and may select a visual effect rather than a damage class.
- What each sacrifice taught in the campaign, mission by mission.
- Whether geysers rose in a campaign mission that says nothing of
  `moreGeysers`, and how often they rose anywhere.
- What `aiSalvageChance` (1 or 100) and `stuffRefreshRate` (1 to 6) did.
- Which creature each Summons conjured, and the damage of Bombardment,
  Thunder Strike and Thunderstorm.
- Whether the Sun Barricade's shield stops shots outright or absorbs
  them, and whether a post could be shot through it.
- The Unit Rate's actual refresh times at slow, medium and fast.

## How to propose something

Open an issue naming the manual passage or the behaviour of the original
that Islefall gets wrong, or the feature that is missing. Rules changes
go in `data/rules.toml` or `data/scripts/rules.rhai` with a note in
`RULES.md` saying what the manual states and what is a guess.
