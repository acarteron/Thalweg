/*
 * tw_thalweg.h - the C ABI of Thalweg (tw-core) for native hosts.
 *
 * Written BY HAND rather than generated: this header IS the contract, so it should be readable and
 * explain itself, independently of the Rust crate's internals. It must stay in step with
 * `src/lib.rs`, and two guards catch it when it does not: `tests/smoke.c` fails to LINK if a
 * function is missing or renamed, and the static assertions below TwVerdict (mirrored by const
 * assertions in `src/lib.rs`) fail to COMPILE if its layout changes on either side. Neither guard
 * sees a changed parameter list; that part is still on whoever edits the two files.
 *
 * WHAT THIS IS. tw-core is a domain-agnostic detection substrate: it routes a timestamped event
 * stream per subject, maintains detection primitives over it (exponential smoothing, Page-Hinkley
 * drift, bounded windows), evaluates a declarative rule pack, and returns an EXPLAINABLE verdict.
 * Normally a domain is written in Rust. This surface lets a host that is not Rust DECLARE one
 * instead: you name your markers, say how each is maintained, write a `.rules` pack, and push
 * numbers. The core keeps every bit of state.
 *
 * TWO WAYS TO DECLARE A DOMAIN. Marker by marker in code (tw_config_new, tw_config_add_marker,
 * tw_config_add_smoothed_marker, tw_config_track_drift), or in one call from a `.domain` text
 * (tw_config_from_domain), which adds kinds, entities and categorical markers: the pack can then
 * say `drone(any) state is engaged` or `becomes drone(role command) state is destroyed`.
 * Either way the value array of tw_engine_ingest is one double per PUSHED slot, and HOSTS PUSH
 * EVERY SLOT, EVERY TICK, IN SLOT ORDER (see tw_config_from_domain for the order;
 * tw_config_slot_count for the length). A .domain may also declare COMPUTED markers (`marker ping
 * = pings > 0`, `marker sweep = sum of pings over 20 seconds`, tw-ffi 0.8.0): the host does not
 * push those, the core derives them from the pushed values.
 *
 * THE DIVISION OF LABOUR, which is the point of the whole design:
 *   - the HOST observes its world and pushes raw per-tick numbers;
 *   - the CORE smooths them, detects regime breaks, keeps the history window, evaluates the rules,
 *     fuses a score, bands it, and says WHY it fired.
 * A host that pre-smooths its own values has reimplemented the core in C++ and lost the
 * determinism that makes a replay equal a live run.
 *
 * USAGE
 *   1. tw_selftest(12) > 0            -- proof of life, no handles, call this first
 *   2. tw_config_new                  -- declare markers, drift, window
 *      or tw_config_from_domain       -- the same from a .domain text, then resolve slot indices
 *                                        and categorical codes by name, once, and read the host
 *                                        metadata (tw_config_slot_meta, tw_config_host_meta)
 *   3. tw_engine_create               -- compile the .rules pack against those markers
 *   4. tw_engine_ingest per tick      -- push values, get a verdict
 *   5. tw_engine_why / has_flag       -- read the explanation and the decision hooks
 *   6. tw_engine_forget                -- when a subject's name is about to be reused
 *   7. tw_engine_destroy              -- and tw_config_free
 *
 * THREE RULES OF THE BOUNDARY, guaranteed on the Rust side:
 *   1. No panic crosses: every call absorbs and returns a neutral value.
 *   2. The caller never frees Rust memory: variable-length output is copied into YOUR buffer. The
 *      only owned objects are the two handles, each with a matching destructor.
 *   3. No concurrent mutation. A handle may be used from any thread, and several threads may READ
 *      the same handle at once, but no call may run at the same time as a call that MUTATES that
 *      handle: tw_engine_ingest, tw_engine_forget and tw_engine_destroy for an engine, every
 *      tw_config_* setter and tw_config_free for a config. Distinct handles are independent. The
 *      simple way to honour it is the game thread only.
 *
 * Every call tolerates a null handle: a host whose init failed should degrade, not crash.
 *
 * An engine that absorbed a panic while updating its state (in tw_engine_ingest or
 * tw_engine_forget) is POISONED: its state may be half-written, so from then on every call on it
 * answers as on a NULL handle. Only tw_engine_destroy still does its job. Destroy it and create a
 * new one.
 */

#ifndef TW_THALWEG_H
#define TW_THALWEG_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* A domain being declared. Consumed by tw_engine_create (which BORROWS it: you still free it). */
typedef struct TwConfig TwConfig;

/* A running detector: the compiled pack plus the state of every subject it has seen. */
typedef struct TwEngine TwEngine;

/* The verdict for one tick. */
typedef struct TwVerdict {
    double base;    /* weighted sum of the maintained markers, before the rule bonus */
    double bonus;   /* capped bonus contributed by the rules that fired */
    double dampen;  /* product of the dampening factors of the rules that fired (1.0 if none) */
    double score;   /* the fused, smoothed, dampened score, 0..=100 */
    uint8_t level;  /* banding of `score`: 0 no signal .. 3 strong signal */
    bool drift;     /* the drift detector fired this tick: a REGIME BREAK, not a threshold */
    uint32_t fired; /* how many rules fired (tw_engine_why says which, and on what evidence) */
    uint32_t flags; /* how many decision flags were raised (tw_engine_has_flag tests them) */
} TwVerdict;

/*
 * The layout of TwVerdict IS the binary contract, so it is checked at compile time: if this header
 * and the Rust struct stop agreeing, the host build fails here instead of reading every field after
 * the change at the wrong offset. Needs C11 or C++11; older compilers simply skip the check.
 */
#if defined(__cplusplus) && __cplusplus >= 201103L
#define TW_STATIC_ASSERT(cond, msg) static_assert(cond, msg)
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define TW_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)
#endif
#ifdef TW_STATIC_ASSERT
TW_STATIC_ASSERT(sizeof(TwVerdict) == 48, "TwVerdict: la taille ne correspond plus a src/lib.rs");
TW_STATIC_ASSERT(offsetof(TwVerdict, base) == 0, "TwVerdict.base a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, bonus) == 8, "TwVerdict.bonus a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, dampen) == 16, "TwVerdict.dampen a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, score) == 24, "TwVerdict.score a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, level) == 32, "TwVerdict.level a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, drift) == 33, "TwVerdict.drift a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, fired) == 36, "TwVerdict.fired a bouge");
TW_STATIC_ASSERT(offsetof(TwVerdict, flags) == 40, "TwVerdict.flags a bouge");
#undef TW_STATIC_ASSERT
#endif

/*
 * SELF TEST: builds a throwaway domain, pushes `ticks` of a rising signal, returns the score
 * reached. No handles, no pointers. THE FIRST CALL TO MAKE from a new host: a value > 0 means the
 * entire stack works inside this process - the link, the DSL, the smoothing, the fusion, the
 * banding. Returns -1.0 if anything panicked.
 */
double tw_selftest(uint32_t ticks);

/* Version of this ABI, which is the tw-ffi crate version ("0.10.0"): one number for both, bumped
 * (minor, in 0.x) whenever the C surface or the .domain / .rules it accepts changes, and (patch)
 * when only what a pack fires changes. Static C string, never freed. Log it at startup.
 *
 * 0.10.0 adds no entry point, and refuses at load what used to be accepted and then misbehave.
 * RELOAD EVERY PACK before you ship it; `err` says what to change.
 *   - tw_engine_create refuses a pack that reaches back further than its window. What a rule reads
 *     adds up when nested, its `for` included, and a window in ticks is checked against the ticks
 *     the pack counts: widen the window. It also refuses `above population quantile`, which never
 *     fired here.
 *   - tw_config_from_domain refuses a formula nested over 64 levels or longer than 256 operations,
 *     which could overflow the stack and abort the host.
 *   - tw_config_add_smoothed_marker returns -1 on a negative weight (tw_engine_create refused it).
 * What a pack fires changes too: a held effect on a windowed or duration-filtered `becomes` now
 * ends when it should, and `occurs while` / `no ... during` remember an event that left the window
 * while its state goes on.
 *
 * 0.9.0 adds four entry points and changes nothing else: tw_engine_flag_count / _item and
 * tw_engine_directive_count / _item list the flags and directives of a subject's last tick.
 *
 * 0.8.1 adds no entry point. Two evaluator fixes make packs fire LESS, never more: a state already
 * on at the oldest tick the window still holds is no longer read as a `becomes` (it rose before
 * the window, and re-read as an edge it fired `precedes`, `occurs` and `no ... during` again on
 * every tick once the real edge had slid out), and `overlapping` requires the two states to hold
 * together for at least one tick (a state starting on the tick the other ends is Allen "meets",
 * and it passed). A pack whose behaviour changes between 0.8.0 and 0.8.1 was firing on one of
 * those two artefacts. */
const char *tw_version(void);

/* The core's score-to-level banding, for a host that fuses a score of its own. */
uint8_t tw_level_of(double score);

/* --- declaring the domain ------------------------------------------------------------------- */

TwConfig *tw_config_new(void);

/*
 * Builds a config from a `.domain` text, in place of a sequence of tw_config_add_* calls. Returns a
 * new config that you OWN (free it with tw_config_free), or NULL on failure with the reason, and its
 * line, written into `err` (pass NULL to ignore it). A non-NULL `err` with `err_cap` > 0 is always
 * left NUL-terminated: the empty string on success. `text` NULL or not UTF-8 is a failure too. The
 * text is only read during the call; you keep ownership of it.
 *
 *     kind drone:
 *       marker state is one of [patrolling, engaged, destroyed]
 *       marker hull smoothed by 0.5 weight 0.25
 *     entity alpha is drone with role command
 *     entity bravo is drone
 *     marker pressure smoothed by 0.3 weight 0.5, drift 0.01 0.15
 *
 * SLOT ORDER, which is the order of the value array of tw_engine_ingest and the marker index of
 * tw_engine_marker: subject markers and entities in FILE order, each entity giving one slot per
 * marker of its kind, in the kind's order. Above: 0 alpha.state, 1 alpha.hull, 2 bravo.state,
 * 3 bravo.hull, 4 pressure. Hosts push every slot, every tick, in slot order. Resolve the indices
 * with tw_config_slot_index rather than hard-coding them.
 *
 * MAINTENANCE comes from the text: `smoothed by A` is a smoothed marker with alpha A per tick,
 * `smoothed with half-life 2 seconds` one smoothed on the TIME axis (its speed does not depend on
 * how often you push), otherwise it is raw; `weight W` is its share of the base score (0 when absent: it feeds rules only); `drift D L`
 * points the drift detector at that slot, restarting on signal (`drift D L no restart` keeps the
 * whole history instead; see tw_config_track_drift). A categorical marker (`is one of`)
 * is raw with weight 0: you push its value's CODE (tw_config_value_code) as a double. The window
 * and the score smoothing come from the text's `window N` (whole ticks, >= 1) or `window 96
 * seconds` (a duration), and `score smoothed by A` (A in (0, 1]) or `score smoothed with half-life
 * 1 second`, when it declares them, and keep their defaults (64 ticks, 0.25) otherwise: no setter
 * call is needed. tw_config_set_window and tw_config_set_score_alpha still override them, duration
 * forms included. Durations are in the unit the pack declares with `timebase`: stamp your ticks in
 * it (seconds by default, milliseconds with `timebase milliseconds`).
 *
 * CADENCE. With the duration forms (half-lives, `window <duration>`), the push rate is yours to
 * change without retuning: the core decays by the time between ticks, not by their count. With
 * `smoothed by` and `window N`, each tick counts, and a faster cadence moves everything faster.
 *
 * The config keeps the declaration, and tw_engine_create compiles the pack against it, so entity
 * selectors (`drone(any)`, `drone(all)`, `drone(bravo)`, `drone(role command)`) and
 * categorical tests (`bravo.state is engaged`) resolve. A config built by tw_config_new has no
 * domain, and a selector in its pack fails to compile with "needs a domain declaration".
 *
 * On such a config, tw_config_add_marker and tw_config_add_smoothed_marker return -1 (its markers
 * ARE the slots), and tw_config_track_drift refuses a categorical slot and otherwise REPLACES the
 * drift the text declared. The grammar is in docs/entities.md.
 *
 * Thread-safety: it creates a new handle, so it races with nothing.
 */
TwConfig *tw_config_from_domain(const char *text, char *err, size_t err_cap);

/*
 * The index of slot `name` ("bravo.state", "pressure") in a config built by tw_config_from_domain:
 * its position in the value array, and its marker index for tw_engine_marker. -1 if the name is
 * unknown, `cfg` or `name` is NULL, or the config was built marker by marker (use the index
 * tw_config_add_* returned). A kind's marker alone ("state") is not a slot. A READ: it may run
 * concurrently with other reads of the same config.
 */
int32_t tw_config_slot_index(const TwConfig *cfg, const char *name);

/*
 * The CODE of `value` in categorical slot `slot` of a config built by tw_config_from_domain: its
 * index in the slot's value set (`is one of [patrolling, engaged, destroyed]` gives 0, 1, 2). Push
 * it as a double in that slot. -1 if the slot is unknown or numeric, the value is not in its set,
 * `cfg` or `value` is NULL, or the config has no domain. A READ, like tw_config_slot_index.
 *
 * Resolve codes once at load. tw_engine_ingest REFUSES a categorical slot whose value is not an
 * integral code of its set (2.5, -1, 3 above): such a value would match no value at all.
 */
int32_t tw_config_value_code(const TwConfig *cfg, int32_t slot, const char *value);

/*
 * How many doubles tw_engine_ingest takes for this config (tw-ffi 0.8.0): the PUSHED slots of its
 * .domain, or every marker of a config built marker by marker. -1 for a NULL config. A .domain's
 * COMPUTED markers are not pushed: their indices run from this count up to the last index
 * tw_config_slot_name knows, and are valid for tw_engine_marker (a debug read of the derived
 * value). A host that sizes its array from this call and resolves names with tw_config_slot_index
 * never has to count slots itself.
 */
int32_t tw_config_slot_count(const TwConfig *cfg);

/*
 * The name of marker `slot` (tw-ffi 0.8.0): a pushed slot's ("bravo.state", "pressure") below
 * tw_config_slot_count, a computed marker's from there on. Same contract as tw_config_slot_meta:
 * the name's length excluding the NUL even when `cap` is too small, -1 when `slot` is out of range
 * or `cfg` is NULL, `buf` always NUL-terminated when non-NULL with cap > 0. Iterating from 0 until
 * -1 lists every marker of the config.
 */
int32_t tw_config_slot_name(const TwConfig *cfg, int32_t slot, char *buf, size_t cap);

/*
 * COMPUTED MARKERS (tw-ffi 0.8.0). A .domain may derive a marker from the markers declared above
 * it instead of having the host push it:
 *
 *     marker pings                                   -- pushed: pings heard this tick
 *     marker ping = pings > 0                        -- 1 or 0: an impulse from a counter
 *     marker exposure = pings > 0, smoothed with half-life 2.4 seconds weight 0.6
 *     marker sweep = sum of pings over 20 seconds    -- a count over a duration of the axis
 *
 * Operations: + - * /, min(a, b), max(a, b), one comparison a > b (1 or 0), parentheses, numbers,
 * and `sum of <marker> over <duration>`. Operands are markers declared ABOVE (so there is no cycle),
 * numeric, of the same subject. A computed marker takes clauses like any other (smoothed, weight,
 * drift, with). It is NOT a slot: tw_engine_ingest takes the pushed values only, and the computed
 * markers have the indices after them (tw_config_slot_count and up), readable with
 * tw_engine_marker. When a rule that read a computed marker fires, tw_engine_why prints the
 * derivation next to the witness: `sonar_sweep[sweep >= 1.5 @ 42s; sweep = sum of pings over 20
 * seconds = 3]`. A `sum ... over` written in seconds under `timebase units` (or the reverse) is
 * refused by tw_engine_create, like a half-life. The grammar is in docs/entities.md.
 */

/*
 * HOST METADATA (tw-ffi 0.5.0). A .domain text may carry data the core stores VERBATIM and NEVER
 * interprets: it changes no slot, no compilation, no score. It lets a host keep its own
 * derivations next to the markers they feed, and read them back here instead of parsing a second
 * file:
 *
 *     host cached-flags [regroup, withdraw, flank]
 *     marker kill-rate smoothed by 0.10 weight 0.75 with from damage_per_player, as rate,
 *                      window 4, full max_hits_per_second
 *     marker assault smoothed by 0.5 with from [kills, damage_dealt], as impulse
 *
 * A value is a word, a number or a list of them. Two ways to read one, so the host needs no
 * parser:
 *   - tw_config_slot_meta / tw_config_host_meta: the WHOLE value as one string. A word as
 *     written; a number in its shortest decimal form (`0.10` reads "0.1", `4` reads "4"); a list
 *     as its items joined by "," with no space ("kills,damage_dealt", "" for []). The natural call
 *     for a scalar (`as`, `window`, `full`).
 *   - *_count then *_item: a list item by item, no splitting. count is the list's length (0 for
 *     []) or 1 for a word or a number; item `index` (from 0) is a list element, or the value itself
 *     at index 0.
 *
 * An entity slot exposes the metadata of its KIND marker: every `p1.hull`, `p2.hull` reads the
 * `with` clause of `marker hull` inside `kind pilot:`.
 *
 * RETURNS. The text functions return the length of the whole text, excluding the NUL, EVEN WHEN
 * `cap` WAS TOO SMALL, like snprintf: a result >= cap means truncated, call again with result + 1
 * bytes (`buf` NULL with `cap` 0 measures). The count functions return the count. All return -1
 * when the key is absent, the slot unknown or negative, the index out of range, the config has
 * no domain (tw_config_new), or `cfg` or `key` is NULL. A non-NULL `buf` with `cap` > 0 is ALWAYS
 * left NUL-terminated: the empty string on -1. All are READS, like tw_config_slot_index, and the
 * config stays readable whatever happens to an engine built from it.
 */
int32_t tw_config_slot_meta(const TwConfig *cfg, int32_t slot, const char *key, char *buf,
                            size_t cap);
int32_t tw_config_slot_meta_count(const TwConfig *cfg, int32_t slot, const char *key);
int32_t tw_config_slot_meta_item(const TwConfig *cfg, int32_t slot, const char *key, int32_t index,
                                 char *buf, size_t cap);

/* The same for the domain-level lines `host <key> <value>`. */
int32_t tw_config_host_meta(const TwConfig *cfg, const char *key, char *buf, size_t cap);
int32_t tw_config_host_meta_count(const TwConfig *cfg, const char *key);
int32_t tw_config_host_meta_item(const TwConfig *cfg, const char *key, int32_t index, char *buf,
                                 size_t cap);

/* Frees a config from tw_config_new or tw_config_from_domain. NULL is accepted, like free(). */
void tw_config_free(TwConfig *cfg);

/*
 * Declares a RAW marker: the pushed value is used as-is. For IMPULSES (1.0 on the tick something
 * happened, 0.0 otherwise) and for values you derive yourself. Returns its index, or -1.
 *
 * Indices are assigned in declaration order, and that same order is what tw_engine_ingest expects
 * its value array in. -1 on a config built by tw_config_from_domain, whose markers are its slots.
 */
int32_t tw_config_add_marker(TwConfig *cfg, const char *name);

/*
 * Declares a SMOOTHED marker: the core keeps an exponential moving average with `alpha` and the
 * rules see the SMOOTHED value. `weight` is its share of the base score - pass 0.0 for a marker
 * that exists only for the rules to reason about. Returns its index, or -1, which includes `alpha`
 * outside (0, 1], a `weight` that is negative, NaN or infinite, and a config built by tw_config_from_domain.
 *
 * Smoothing is what turns a jittery per-event signal into a STATE that an interval operator
 * (`during`, `overlapping`) can reason about. Impulses stay raw; levels and rates get smoothed.
 */
int32_t tw_config_add_smoothed_marker(TwConfig *cfg, const char *name, double alpha, double weight);

/*
 * Points the Page-Hinkley drift detector at marker `index`. This is the single `drift_rising`
 * channel the rules can test. It detects a SUSTAINED CHANGE OF REGIME, which is a different
 * question from "is this value high" - that is what makes it worth having. Returns false if the
 * index is unknown, a parameter is out of range, or the index is a categorical slot of a config
 * built by tw_config_from_domain (a code is not a magnitude).
 *
 * `delta` is the tolerated slope, `lambda` the accumulated deviation that trips it. Lower lambda =
 * quicker and noisier. Both must be finite; `delta` >= 0 (0 is the detector with no slack) and
 * `lambda` > 0.
 *
 * `restart_on_signal` decides what a declared change point does to the detector's own reference,
 * and it is the difference between drift being an EVENT and drift being a state:
 *   - true  : the detector re-bases on the regime it just found. One break, one signal. This is
 *             what you want if your rules test `drift rising` every tick.
 *   - false : the reference stays the whole history, so a subject that moved up and STAYED up keeps
 *             signalling. Right for a reader asking "has this ever escalated", wrong for a tick
 *             loop, where it makes the flag a function of how long the session has run.
 */
bool tw_config_track_drift(TwConfig *cfg, int32_t index, double delta, double lambda,
                           bool restart_on_signal);

/*
 * How many ticks of history the windowed and temporal operators can see. MUST cover the widest
 * window any rule asks for, and the longest `for`, or those rules can never match or are cut
 * short. tw_engine_create refuses a pack that counts more ticks than this (`over the last 10
 * events` needs 10, an edge needs 2); its durations cannot be checked against a count of ticks
 * without knowing the cadence, so those are on the host. A `window <duration>` in the .domain text
 * IS checked against them: a pack that reaches back further is refused, and what a rule reads adds
 * up when nested (`becomes x high for at least 2 seconds` held `for 3 seconds` needs 5). Default 64,
 * or the `window` of the .domain text (this call overrides it, a `window <duration>` included).
 * A `ticks` of 0 is ignored: the previous setting stays, since a window that holds nothing would
 * make every temporal rule false forever.
 */
void tw_config_set_window(TwConfig *cfg, uint32_t ticks);

/*
 * Smoothing of the fused score itself: how fast the verdict may move. Default 0.25, or the `score
 * smoothed` of the .domain text (this call overrides it, a half-life included). Returns false, and keeps the previous
 * value, if `alpha` is outside (0, 1]. (It used to return void; a host built against that older
 * declaration keeps working and simply ignores the result.)
 */
bool tw_config_set_score_alpha(TwConfig *cfg, double alpha);

/* --- running it ----------------------------------------------------------------------------- */

/*
 * Compiles `rules_src` against `cfg` and returns a running engine, or NULL on failure with the
 * reason written into `err` (pass NULL to ignore it). A non-NULL `err` with `err_cap` > 0 is
 * always left NUL-terminated: the empty string on success.
 *
 * The usual failure is a pack naming a marker the config never declared - catch it at startup
 * rather than wondering during play why a rule never fires.
 */
TwEngine *tw_engine_create(const TwConfig *cfg, const char *rules_src, char *err, size_t err_cap);

void tw_engine_destroy(TwEngine *handle);

/*
 * Pushes one tick for `subject`: `count` raw marker values IN DECLARATION ORDER (slot order for a
 * config built by tw_config_from_domain), stamped `ts` units of host time (see
 * tw_engine_units_per_second). Writes the verdict to `out` (may be NULL).
 *
 * Returns false if the call was malformed, INCLUDING when `count` is not exactly the number of
 * markers you declared. That is a refusal on purpose: padding a short array with zeros would pin a
 * marker at 0 for the rest of the session, and a marker pinned at 0 is a rule that never fires,
 * reported by nothing. The pack compiler already refuses a marker name it does not know; this is
 * the same contract enforced at the other end.
 *
 * A value that is NaN or infinite is REFUSED too (false, nothing changes): absorbed into a smoothed
 * marker it would stay there for the rest of the session. So is, for a config built by
 * tw_config_from_domain, a categorical slot whose value is not an integral code of its value set
 * (see tw_config_value_code): it would match no value, and the slot would silently read as "none
 * of them". `values` may be NULL only when `count` is 0, which is only valid for a config that
 * declared no marker.
 *
 * `subject` is any UTF-8 string: one per patrol, per player, per account. The core keeps a
 * separate series and separate state for each, which is what lets one subject escalate while
 * another stays calm. A name that is not valid UTF-8 (an ANSI code-page string on Windows, say)
 * is REFUSED (false, nothing changes), on every call that takes a subject.
 *
 * `ts` MATTERS. The temporal operators' bounds live on this axis, so a host that always passes 0
 * will find that `precedes within N seconds` never matches. Stamps must not decrease for one
 * subject: a tick older than the subject's previous one is REFUSED (false, nothing changes), since
 * it would land in the history out of order. So is a stamp outside [-2^62, 2^62], beyond which a
 * time delta can overflow. (tw-ffi 0.7.0; earlier versions accepted both and read garbage.)
 */
bool tw_engine_ingest(TwEngine *handle, const char *subject, int64_t ts, const double *values,
                      size_t count, TwVerdict *out);

/*
 * Forgets everything about `subject`: smoothing state, drift accumulator, history window, last
 * verdict. Returns whether there was anything to forget. Other subjects are untouched.
 *
 * CALL THIS WHEN THE THING A SUBJECT NAMES STOPS EXISTING. Subject names normally come from a pool
 * the host reuses - a slot, a squad id, a session number - and without this the next tenant of a
 * name inherits its predecessor's series: the same situation then scores differently depending on
 * who held the name before, which looks exactly like the detector being wrong. It is also what
 * bounds memory if your subject names are unbounded.
 */
bool tw_engine_forget(TwEngine *handle, const char *subject);

/*
 * How many `ts` units make one second, as the pack's `timebase` directive declares: 1 for the
 * default (seconds), 1000 for milliseconds, -1 for `timebase units` (an axis that is not time: a
 * cycle, a turn, a transaction number, with durations written in units). 0 if the handle is NULL.
 *
 * CHECK THIS AGAINST YOUR OWN CLOCK AT STARTUP. The pack writes its bounds in seconds and you stamp
 * whatever you stamp; nothing else here can notice when the two stop agreeing, and the symptom is
 * every temporal rule quietly meaning something other than what it says. A host that ticks at 4 Hz
 * and stamps a tick counter is pushing 4 units per second, so its pack must say so.
 */
double tw_engine_units_per_second(const TwEngine *handle);

/* Reads back the last verdict of `subject` without ingesting. False if the subject is unknown. */
bool tw_engine_verdict(const TwEngine *handle, const char *subject, TwVerdict *out);

/*
 * Was decision flag `flag` raised by this subject's last tick? This is how you wire a rule to an
 * effect without the core ever knowing what the effect is: the pack says `then flag on regroup`,
 * and the host decides what scrambling means.
 */
bool tw_engine_has_flag(const TwEngine *handle, const char *subject, const char *flag);

/*
 * The NUMBER this subject's last tick published under `name` (`then set wave_delay to 12`), written
 * to *out. False, and *out untouched, if no fired rule set that name.
 *
 * The quantified sibling of tw_engine_has_flag: a flag says "this holds", a directive says "and
 * here is how much". Same division of labour - the pack names it, the host decides what twelve
 * means. A function and not a TwVerdict field on purpose: that struct is the binary contract you
 * linked against, and growing it would break every build already shipped.
 *
 * If several fired rules set the same name, the one furthest down the pack wins.
 */
bool tw_engine_directive(const TwEngine *handle, const char *subject, const char *name,
                         double *out);

/*
 * LISTING the flags and directives of this subject's last tick, for a host that does not know
 * their names in advance, or folds the directives its own way (a product, a sum, a maximum)
 * where tw_engine_directive keeps the last writer.
 *
 * The counts give the items in FIRING order, one per fired `flag on` / `set`, a name repeated
 * when two rules raise or set it: 0 when none, -1 for an unknown subject or a NULL or poisoned
 * handle.
 *
 * The items copy the name of item `index` into `buf` and return its length excluding the NUL,
 * even when `cap` is too small (snprintf-style); -1 for an index outside the count or an unknown
 * subject. A non-NULL `buf` with `cap` > 0 is always left NUL-terminated (the empty string on -1).
 * tw_engine_directive_item also writes the value to *value when `value` is not NULL, and leaves it
 * untouched on -1.
 */
int32_t tw_engine_flag_count(const TwEngine *handle, const char *subject);
int32_t tw_engine_flag_item(const TwEngine *handle, const char *subject, int32_t index, char *buf,
                            size_t cap);
int32_t tw_engine_directive_count(const TwEngine *handle, const char *subject);
int32_t tw_engine_directive_item(const TwEngine *handle, const char *subject, int32_t index,
                                 char *buf, size_t cap, double *value);

/*
 * The maintained (post-smoothing) value of marker `index`: what the detector thinks it is now.
 * Returns 0.0 for an unknown subject or an index outside the declared markers, which a real
 * value of 0 cannot be told from: check the subject exists (tw_engine_ingest returned true for
 * it) and that tw_config_slot_name knows the index (computed markers included, which
 * tw_config_slot_count leaves out) before reading, if the difference matters.
 */
double tw_engine_marker(const TwEngine *handle, const char *subject, int32_t index);

/*
 * Copies the PROVENANCE of this subject's last tick into `buf`, NUL-terminated: which rules fired,
 * on what evidence, at what instant. Returns bytes written excluding the NUL; 0 if none fired.
 *
 * A non-NULL `buf` with `cap` > 0 is ALWAYS left NUL-terminated, whatever happens: unknown subject,
 * NULL handle or subject, poisoned engine all give the empty string. Output longer than `cap` - 1
 * bytes is truncated (never inside a multi-byte character) and still terminated.
 *
 * With a domain, the provenance names entities and values, never codes: `any[alpha.state,
 * bravo.state] is engaged (matched bravo.state)`, `becomes alpha.state is destroyed`.
 *
 * This is the explainability crossing the ABI, and it is not decoration: without it the host sees a
 * number move and cannot say why, which is the thing Thalweg exists to avoid.
 */
size_t tw_engine_why(const TwEngine *handle, const char *subject, char *buf, size_t cap);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* TW_THALWEG_H */
