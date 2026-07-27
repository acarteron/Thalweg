/*
 * tw_thalweg.h - the C ABI of Thalweg (tw-core) for native hosts.
 *
 * Written BY HAND rather than generated: this header IS the contract, so it should be readable and
 * explain itself, independently of the Rust crate's internals. It must stay in step with
 * `src/lib.rs`; `tests/smoke.c` fails at link time if the two drift apart.
 *
 * WHAT THIS IS. tw-core is a domain-agnostic detection substrate: it routes a timestamped event
 * stream per subject, maintains detection primitives over it (exponential smoothing, Page-Hinkley
 * drift, bounded windows), evaluates a declarative rule pack, and returns an EXPLAINABLE verdict.
 * Normally a domain is written in Rust. This surface lets a host that is not Rust DECLARE one
 * instead: you name your markers, say how each is maintained, write a `.rules` pack, and push
 * numbers. The core keeps every bit of state.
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
 *   3. tw_engine_create               -- compile the .rules pack against those markers
 *   4. tw_engine_ingest per tick      -- push values, get a verdict
 *   5. tw_engine_why / has_flag       -- read the explanation and the decision hooks
 *   6. tw_engine_destroy              -- and tw_config_free
 *
 * THREE RULES OF THE BOUNDARY, guaranteed on the Rust side:
 *   1. No panic crosses: every call absorbs and returns a neutral value.
 *   2. The caller never frees Rust memory: variable-length output is copied into YOUR buffer. The
 *      only owned objects are the two handles, each with a matching destructor.
 *   3. One thread. Neither handle is synchronised. Game thread only.
 *
 * Every call tolerates a null handle: a host whose init failed should degrade, not crash.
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
 * SELF TEST: builds a throwaway domain, pushes `ticks` of a rising signal, returns the score
 * reached. No handles, no pointers. THE FIRST CALL TO MAKE from a new host: a value > 0 means the
 * entire stack works inside this process - the link, the DSL, the smoothing, the fusion, the
 * banding. Returns -1.0 if anything panicked.
 */
double tw_selftest(uint32_t ticks);

/* Version of this ABI (static C string, never freed). Log it at startup. */
const char *tw_version(void);

/* The core's score-to-level banding, for a host that fuses a score of its own. */
uint8_t tw_level_of(double score);

/* --- declaring the domain ------------------------------------------------------------------- */

TwConfig *tw_config_new(void);
void tw_config_free(TwConfig *cfg);

/*
 * Declares a RAW marker: the pushed value is used as-is. For IMPULSES (1.0 on the tick something
 * happened, 0.0 otherwise) and for values you derive yourself. Returns its index, or -1.
 *
 * Indices are assigned in declaration order, and that same order is what tw_engine_ingest expects
 * its value array in.
 */
int32_t tw_config_add_marker(TwConfig *cfg, const char *name);

/*
 * Declares a SMOOTHED marker: the core keeps an exponential moving average with `alpha` and the
 * rules see the SMOOTHED value. `weight` is its share of the base score - pass 0.0 for a marker
 * that exists only for the rules to reason about. Returns its index, or -1.
 *
 * Smoothing is what turns a jittery per-event signal into a STATE that an interval operator
 * (`during`, `overlapping`) can reason about. Impulses stay raw; levels and rates get smoothed.
 */
int32_t tw_config_add_smoothed_marker(TwConfig *cfg, const char *name, double alpha, double weight);

/*
 * Points the Page-Hinkley drift detector at marker `index`. This is the single `drift_rising`
 * channel the rules can test. It detects a SUSTAINED CHANGE OF REGIME, which is a different
 * question from "is this value high" - that is what makes it worth having. Returns false if the
 * index is unknown.
 *
 * `delta` is the tolerated slope, `lambda` the accumulated deviation that trips it. Lower lambda =
 * quicker and noisier.
 */
bool tw_config_track_drift(TwConfig *cfg, int32_t index, double delta, double lambda);

/*
 * How many ticks of history the windowed and temporal operators can see. MUST cover the widest
 * window any rule asks for, or those rules can never match. Default 64.
 */
void tw_config_set_window(TwConfig *cfg, uint32_t ticks);

/* Smoothing of the fused score itself: how fast the verdict may move. Default 0.25. */
void tw_config_set_score_alpha(TwConfig *cfg, double alpha);

/* --- running it ----------------------------------------------------------------------------- */

/*
 * Compiles `rules_src` against `cfg` and returns a running engine, or NULL on failure with the
 * reason written into `err` (pass NULL to ignore it).
 *
 * The usual failure is a pack naming a marker the config never declared - catch it at startup
 * rather than wondering during play why a rule never fires.
 */
TwEngine *tw_engine_create(const TwConfig *cfg, const char *rules_src, char *err, size_t err_cap);

void tw_engine_destroy(TwEngine *handle);

/*
 * Pushes one tick for `subject`: `count` raw marker values IN DECLARATION ORDER, stamped `ts`
 * seconds of host time. Writes the verdict to `out` (may be NULL). Returns false only if the call
 * was malformed.
 *
 * `subject` is any string: one per patrol, per player, per account. The core keeps a separate
 * series and separate state for each, which is what lets one subject escalate while another stays
 * calm.
 *
 * `ts` MATTERS. The temporal operators' bounds live on this axis, so a host that always passes 0
 * will find that `precedes within N seconds` never matches.
 */
bool tw_engine_ingest(TwEngine *handle, const char *subject, int64_t ts, const double *values,
                      size_t count, TwVerdict *out);

/* Reads back the last verdict of `subject` without ingesting. False if the subject is unknown. */
bool tw_engine_verdict(const TwEngine *handle, const char *subject, TwVerdict *out);

/*
 * Was decision flag `flag` raised by this subject's last tick? This is how you wire a rule to an
 * effect without the core ever knowing what the effect is: the pack says `then flag on scramble`,
 * and the host decides what scrambling means.
 */
bool tw_engine_has_flag(const TwEngine *handle, const char *subject, const char *flag);

/* The maintained (post-smoothing) value of marker `index`: what the detector thinks it is now. */
double tw_engine_marker(const TwEngine *handle, const char *subject, int32_t index);

/*
 * Copies the PROVENANCE of this subject's last tick into `buf`, NUL-terminated: which rules fired,
 * on what evidence, at what instant. Returns bytes written excluding the NUL; 0 if none fired.
 *
 * This is the explainability crossing the ABI, and it is not decoration: without it the host sees a
 * number move and cannot say why, which is the thing Thalweg exists to avoid.
 */
size_t tw_engine_why(const TwEngine *handle, const char *subject, char *buf, size_t cap);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* TW_THALWEG_H */
