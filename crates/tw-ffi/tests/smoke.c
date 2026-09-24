/*
 * smoke.c - the test that proves the ABI to a NON-Rust caller.
 *
 * The Rust tests in `src/lib.rs` exercise the same functions, but they call them from Rust: they
 * prove the logic and nothing about C linkage. This file is plain C, links the STATIC library, and
 * includes only the public header. If it runs, an Unreal (or Unity, or C++ service) module doing
 * exactly the same thing will run too.
 *
 * It also doubles as the worked example of the surface: declare markers, compile a pack, push
 * ticks, read the verdict and the explanation.
 *
 * `cargo test -p tw-ffi` compiles and runs it (tests/smoke.rs), so it cannot rot unnoticed. By hand:
 *   cargo build --release -p tw-ffi
 *   clang -std=c11 tests/smoke.c -Iinclude ../../target/release/libtw_ffi.a -lm -ldl -lpthread -o smoke
 */

#include <math.h>
#include <stdio.h>
#include <string.h>

#include "tw_thalweg.h"

static int failures = 0;

static void check(int condition, const char *what)
{
	if (condition) {
		printf("  ok   %s\n", what);
	} else {
		printf("  FAIL %s\n", what);
		failures++;
	}
}

/*
 * A miniature domain, written the way a host actually would: a smoothed pressure that carries the
 * score, a raw impulse the temporal rules key on, and drift watching the smoothed one.
 */
static const char *RULES =
	"rule sustained:\n"
	"  when pressure high\n"
	"  then add 25 points\n"
	"  because \"la pression est soutenue\"\n"
	"\n"
	"rule regime_break:\n"
	"  when drift rising\n"
	"  then flag on escalate\n"
	"  because \"rupture de regime: le sujet a change de comportement\"\n"
	"\n"
	"rule burst:\n"
	"  when spike high\n"
	"  then flag on alarm\n"
	"  because \"impulsion isolee\"\n"
	"\n"
	"rule cadence:\n"
	"  when spike high at least once over the last 5 events\n"
	"  then set backoff to 12\n"
	"  because \"une impulsion recente: on laisse retomber\"\n";

int main(void)
{
	printf("Thalweg ABI C, version %s\n", tw_version());

	/* 1. Proof of life: one call, no state, no pointers. */
	double self = tw_selftest(12);
	printf("\n[1] autotest (12 ticks) -> score %.2f\n", self);
	check(self > 0.0, "l'autotest score");
	check(self <= 100.0, "le score reste borne");

	/* 2. On DECLARE le domaine: c'est ce qu'un hote non-Rust ne pouvait pas faire avant. */
	TwConfig *cfg = tw_config_new();
	int32_t pressure = tw_config_add_smoothed_marker(cfg, "pressure", 0.3, 1.0);
	int32_t spike = tw_config_add_marker(cfg, "spike");
	printf("\n[2] marqueurs declares: pressure=%d spike=%d\n", pressure, spike);
	check(pressure == 0 && spike == 1, "les indices suivent l'ordre de declaration");
	check(tw_config_track_drift(cfg, pressure, 0.01, 0.15, true), "la derive suit le marqueur lisse");
	check(!tw_config_track_drift(cfg, 99, 0.01, 0.15, true), "un indice inconnu est refuse");
	tw_config_set_window(cfg, 32);

	/* 3. Le pack est compile CONTRE ces marqueurs: un nom inconnu echoue ici, pas en jeu. */
	char err[256] = { 0 };
	TwEngine *engine = tw_engine_create(cfg, RULES, err, sizeof err);
	printf("\n[3] compilation du pack -> %s\n", engine ? "ok" : err);
	check(engine != NULL, "le pack compile contre les marqueurs declares");

	TwEngine *bad = tw_engine_create(cfg, "rule x:\n  when ghost high\n  then add 1 points\n  because \"y\"\n",
					 err, sizeof err);
	check(bad == NULL, "un marqueur non declare est refuse");
	check(strstr(err, "ghost") != NULL, "l'erreur nomme le marqueur fautif");
	printf("      erreur rapportee: \"%s\"\n", err);

	tw_config_free(cfg); /* le moteur n'en depend plus */

	/* 4. On pousse des ticks. Le coeur lisse, detecte, fenetre, evalue, fusionne, bande. */
	TwVerdict v = { 0 };
	for (int64_t ts = 0; ts < 20; ts++) {
		double values[2] = { 1.0, 0.0 };
		tw_engine_ingest(engine, "subject-a", ts, values, 2, &v);
	}
	printf("\n[4] 20 ticks de pression -> score %.2f (bande %u), base %.2f, bonus %.1f, %u regles\n",
	       v.score, v.level, v.base, v.bonus, v.fired);
	check(v.score > 0.0, "le score monte");
	check(v.fired >= 1, "au moins une regle a tire");
	check(v.level == tw_level_of(v.score), "la bande correspond au score");
	check(tw_engine_marker(engine, "subject-a", pressure) > 0.0, "le marqueur lisse est lisible");

	/* 5. Les SUJETS sont independants: c'est le multiplexeur natif du coeur. */
	double calm[2] = { 0.0, 0.0 };
	tw_engine_ingest(engine, "subject-b", 20, calm, 2, NULL);
	TwVerdict vb = { 0 };
	check(tw_engine_verdict(engine, "subject-b", &vb), "le second sujet a un verdict");
	check(vb.score < v.score, "un sujet calme reste sous un sujet sous pression");
	check(!tw_engine_verdict(engine, "jamais-vu", &vb), "un sujet inconnu ne rend rien");

	/* 6. Les FLAGS: la ou une regle devient une decision du jeu. */
	check(!tw_engine_has_flag(engine, "subject-a", "alarm"), "pas d'alarme sans impulsion");
	double burst[2] = { 1.0, 1.0 };
	tw_engine_ingest(engine, "subject-a", 21, burst, 2, &v);
	check(tw_engine_has_flag(engine, "subject-a", "alarm"), "l'impulsion leve l'alarme");

	/*
	 * 6bis. Les DIRECTIVES: un flag dit "ca tient", une directive dit "et voici combien". La
	 * regle `cadence` tire sur une fenetre EXISTENTIELLE, donc elle reste vraie quelques ticks
	 * apres l'impulsion - c'est exactement ce qu'un hote veut pour temporiser.
	 */
	double backoff = -1.0;
	check(tw_engine_directive(engine, "subject-a", "backoff", &backoff),
	      "l'impulsion recente publie une directive");
	printf("\n[6bis] directive backoff = %.0f\n", backoff);
	check(backoff == 12.0, "la valeur traverse l'ABI intacte");
	double absent = -1.0;
	check(!tw_engine_directive(engine, "subject-a", "jamais-posee", &absent),
	      "un nom que personne ne pose rend faux");
	check(absent == -1.0, "et laisse la sortie intacte");
	check(!tw_engine_directive(engine, "jamais-vu", "backoff", &absent),
	      "un sujet inconnu rend faux");

	/* 7. La PROVENANCE: pourquoi, pas seulement combien. */
	char why[512] = { 0 };
	size_t n = tw_engine_why(engine, "subject-a", why, sizeof why);
	printf("\n[7] provenance (%zu octets):\n      %s\n", n, why);
	check(n == strlen(why), "le retour est la longueur ecrite");
	check(strstr(why, "burst") != NULL, "la provenance nomme la regle qui a tire");

	/* 8. L'AXE TEMPOREL que le pack declare, a confronter a l'horloge de l'hote. */
	printf("\n[8] axe temporel: %.0f unite(s) par seconde\n", tw_engine_units_per_second(engine));
	check(tw_engine_units_per_second(engine) == 1.0, "sans directive, le pack parle en secondes");

	/*
	 * 9. OUBLIER un sujet. "subject-a" pourrait etre reattribue a autre chose; sans cet appel le
	 * nouveau venu heriterait du lissage, de la derive et de la fenetre de son predecesseur.
	 */
	printf("\n[9] oubli d'un sujet\n");
	check(tw_engine_forget(engine, "subject-a"), "le sujet est oublie");
	check(!tw_engine_forget(engine, "subject-a"), "et il n'y a plus rien a oublier");
	check(!tw_engine_verdict(engine, "subject-a", &v), "il ne rend plus de verdict");
	double fresh[2] = { 0.0, 0.0 };
	tw_engine_ingest(engine, "subject-a", 22, fresh, 2, &v);
	check(tw_engine_marker(engine, "subject-a", pressure) == 0.0,
	      "le nouveau locataire du nom repart de zero");
	check(tw_engine_verdict(engine, "subject-b", &vb), "les autres sujets sont intacts");

	/* 10. L'ARITE est verifiee: un tableau du mauvais compte est refuse, pas complete de zeros. */
	printf("\n[10] arite de l'ingest\n");
	double two[2] = { 1.0, 1.0 };
	check(!tw_engine_ingest(engine, "subject-c", 23, two, 1, NULL), "trop court: refuse");
	check(!tw_engine_ingest(engine, "subject-c", 23, two, 3, NULL), "trop long: refuse");
	check(tw_engine_ingest(engine, "subject-c", 23, two, 2, NULL), "le bon compte passe");

	/* 11. La frontiere absorbe les appels fautifs au lieu de faire tomber l'hote. */
	printf("\n[11] appels fautifs\n");
	double one[1] = { 1.0 };
	check(!tw_engine_ingest(NULL, "s", 0, one, 1, NULL), "handle NULL: refuse sans crash");
	check(tw_engine_marker(NULL, "s", 0) == 0.0, "lecture sur NULL: valeur neutre");
	check(tw_engine_why(NULL, "s", NULL, 0) == 0, "tampon NULL: rien d'ecrit");
	check(!tw_engine_has_flag(NULL, "s", "f"), "flag sur NULL: faux");
	check(!tw_engine_forget(NULL, "s"), "oubli sur NULL: faux");
	check(tw_engine_units_per_second(NULL) == 0.0, "axe sur NULL: neutre");
	/* subject-c vient de tirer `sustained` et `burst`: sa provenance deborde largement 8 octets. */
	char tiny[8];
	memset(tiny, 'x', sizeof tiny);
	size_t cut = tw_engine_why(engine, "subject-c", tiny, sizeof tiny);
	check(cut == sizeof tiny - 1, "capacite minuscule: tronque au plus juste");
	check(tiny[sizeof tiny - 1] == '\0', "et garde la place du nul");
	check(strlen(tiny) == sizeof tiny - 1, "la chaine tronquee a la longueur rendue");
	tw_engine_destroy(NULL); /* comme free(NULL) */
	tw_config_free(NULL);

	/* 12. La frontiere REFUSE ce qui empoisonnerait le score, et ne laisse jamais un tampon sale. */
	printf("\n[12] entrees non finies, parametres invalides, tampons\n");
	check(sizeof(TwVerdict) == 48, "TwVerdict fait 48 octets des deux cotes");
	double poison[2] = { NAN, 0.0 };
	check(!tw_engine_ingest(engine, "subject-d", 24, poison, 2, NULL), "un NaN est refuse");
	double inf[2] = { 0.0, INFINITY };
	check(!tw_engine_ingest(engine, "subject-d", 24, inf, 2, NULL), "un infini aussi");
	check(!tw_engine_verdict(engine, "subject-d", &vb), "et le refus n'a pas cree le sujet");
	char dirty[16];
	memset(dirty, 'x', sizeof dirty);
	check(tw_engine_why(engine, "jamais-vu", dirty, sizeof dirty) == 0 && dirty[0] == '\0',
	      "sujet inconnu: le tampon est une chaine vide, pas de la memoire sale");
	memset(dirty, 'x', sizeof dirty);
	tw_engine_why(NULL, "s", dirty, sizeof dirty);
	check(dirty[0] == '\0', "handle NULL: pareil");
	TwConfig *bad_cfg = tw_config_new();
	check(tw_config_add_smoothed_marker(bad_cfg, "p", NAN, 1.0) == -1, "alpha NaN: refuse");
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 1.5, 1.0) == -1, "alpha > 1: refuse");
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 0.0, 1.0) == -1, "alpha 0: refuse");
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 0.3, NAN) == -1, "poids NaN: refuse");
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 0.3, 1.0) == 0, "les refus n'ont pas pris d'indice");
	check(!tw_config_track_drift(bad_cfg, 0, 0.01, 0.0, true), "lambda 0: refuse");
	check(!tw_config_track_drift(bad_cfg, 0, -0.01, 0.15, true), "delta negatif: refuse");
	check(!tw_config_set_score_alpha(bad_cfg, NAN), "score_alpha NaN: refuse");
	check(tw_config_set_score_alpha(bad_cfg, 0.5), "score_alpha 0.5: accepte");
	tw_config_free(bad_cfg);

	tw_engine_destroy(engine);

	printf("\n%s (%d echec%s)\n", failures ? "ECHEC" : "TOUT PASSE", failures,
	       failures == 1 ? "" : "s");
	return failures ? 1 : 0;
}
