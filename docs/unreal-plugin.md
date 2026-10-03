# Unreal plugin with a domain derived from Blueprints: design note

Status: proposed, 2026-10-03. Nothing here is implemented yet. The plugin will get **its own
project** (a dedicated repository, separate from Thalweg and from any game); this note records the
design until that project exists, and moves there when it does.

The goal: a studio drops a Thalweg plugin into an Unreal project, the artists and designers keep
building Blueprints as they do today, and the `.domain` ([entities.md](entities.md)) is generated
from those Blueprints as far as possible. Only the decisions (the `.rules` pack, the weights) stay
written by hand.

## Why

- **The plugin already exists, inside one game.** bp-integration's `ThalwegDirector` is an Unreal
  runtime module over the C ABI (subsystem, vendored `libtw_ffi`, one tick per second). It is not
  reusable as is: it is tied to that game's swarm, and it reads its domain from a RON file with its
  own C++ parser.
- **The domain duplicates what the Blueprints already say.** A vessel Blueprint already has a combat
  state enum, a hull value, a role. Writing the same vocabulary again in a domain file, and keeping
  both in step by hand, is the duplication `.domain` was meant to remove ([entities.md](entities.md),
  "Why"), one level further up.
- **Renames break silently today.** An artist renaming an enum value breaks the rules that test it,
  and nobody sees it before play. Generated and checked in the editor, the break shows at save time.

## What the reflection system can derive

The `.domain` model maps onto what an artist already handles. The plugin provides two components
and one Blueprint node; everything else is read by reflection.

| Blueprint side | `.domain` side | Derived automatically |
|---|---|---|
| A Blueprint class carrying a `UThalwegEntityComponent` | `kind <class name>:` | Yes |
| An enum variable (`BlueprintType` enum, e.g. `EVesselState`) | `marker state is one of [patrolling, searching, ...]` | Yes: the enum's values are the value set, in enum order |
| A float or int variable in the "Thalweg" category | a raw numeric marker | Yes, by category convention (opt-in) |
| A Gameplay Tag or enum set on the component instance | an attribute (`with role lead`) | Yes |
| A Blueprint carrying a `UThalwegSubjectComponent` (squad, patrol) | the subject (one account per instance) | Yes, once the component is placed |
| A "Thalweg Pulse (name)" node in a graph | an impulse marker | Yes, by scanning the graphs for the node |

The opt-in matters: the generator must not turn every float of a Blueprint into a slot. A variable
becomes a marker only through the component and the category.

## What cannot be derived

1. **How many entities.** Entities are static ([entities.md](entities.md), decision 1) while enemies
   are spawned. The entity component carries a `MaxInstances` per kind; the generator declares that
   many entities, and the runtime assigns slots to actors and pushes `absent` for an empty slot, as
   [watch.domain](../examples/domains/watch.domain) does.
2. **Scoring: `weight`, `smoothed by`, `drift`, `window`, `score smoothed by`.** These are design
   choices, not structure. The component offers defaults (raw, weight 0, so the marker feeds rules
   only); a designer sets the rest. The core has a single drift channel per domain.
3. **Counts and arithmetic between markers** (`sweep`, the pings of the last 20 seconds). They stay
   out of the rules by design. Once computed markers exist ([computed-markers.md](computed-markers.md))
   they are declared in the domain; until then they stay host code.
4. **Value order.** The enum order becomes the code order, and the first value is what an unpushed
   slot reads. The generator skips hidden entries (`_MAX`) and reports a reordered enum, since that
   changes the meaning of every stored code.
5. **Impulses from event dispatchers.** Binding any Blueprint dispatcher without knowing its
   signature is possible through reflection but fragile; an explicit "Thalweg Pulse" node is the
   supported path.

## Architecture

Two modules, in the plugin's own project:

- **`ThalwegDirectorEditor` (Editor module, new).**
  - Scans the Asset Registry for Blueprints carrying the two components and generates
    `Thalweg/<name>.domain`.
  - Re-validates on every save of a Blueprint or of the `.rules` pack: `tw_config_from_domain`, then
    `tw_engine_create` against the pack, errors in the Message Log with their line. A renamed value
    gives the core's own error (`expected one of ...`) at save time, not at play time.
  - The generated `.domain` stays a committed text file: it is what the core reads, and a diff shows
    what an asset change did to the vocabulary. The generator owns it; a hand edit is overwritten,
    and the file says so in its header.
- **`ThalwegDirector` (Runtime module, generalised from bp-integration's).**
  - Builds its config with `tw_config_from_domain`, replacing the RON parser.
  - Resolves slot indices and value codes once at load (`tw_config_slot_index`,
    `tw_config_value_code`).
  - On each tick, reads the marked properties through `FProperty` and pushes every slot in slot
    order; pulses accumulate between ticks and are pushed on the next one.
  - Hand-written `Record*` calls remain for facts that are not properties.

## Prerequisites and risks

- **tw-ffi version.** The plugin needs tw-ffi 0.6.0 or later: `tw_config_from_domain` (0.4.0), the
  host metadata its generator writes (0.5.0) and the durations that free the tick cadence (0.6.0).
  bp-integration vendors 0.3.0. Migrating bp-integration to `.domain` ([analysis.md](analysis.md),
  stage 2) comes first and is what the plugin is extracted from.
- **Library builds.** A distributable plugin needs `tw-ffi` built by CI for each platform, not on a
  workstation ([analysis.md](analysis.md), stage 1).
- **Licence.** Thalweg is GPL-3.0-or-later. Distributing the plugin (Fab, or linked into a closed
  game) needs the licence decision of stage 1 first.
- **The domain describes state, not decisions.** A threshold appearing in the generated domain, or
  on the component, means the decision is leaking back into the engine; thresholds stay in the pack.

## Work items, in order

1. Migrate bp-integration to `.domain` and tw-ffi 0.6.0 or later (already planned).
2. Create the plugin's own project and extract `ThalwegDirector` into it, generic over the game.
3. The two components and the "Thalweg Pulse" node; the runtime sampler by reflection.
4. The editor generator and its save-time validation.
5. bp-integration consumes the plugin and drops its in-tree copy.
