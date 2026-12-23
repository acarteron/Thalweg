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

/*
 * The same kind of host, with its domain DECLARED in a `.domain` text: three drones (a
 * categorical state, a smoothed hull), the first one leading, and a subject-level threat watched
 * by the drift detector. Slots: 0 alpha.state, 1 alpha.hull, 2 bravo.state, 3 bravo.hull,
 * 4 charlie.state, 5 charlie.hull, 6 threat.
 */
static const char *SQUAD_DOMAIN =
	"kind drone:\n"
	"  marker state is one of [patrolling, engaged, destroyed]\n"
	"  marker hull smoothed by 0.5 weight 0.25\n"
	"\n"
	"entity alpha is drone with role command\n"
	"entity bravo is drone\n"
	"entity charlie is drone\n"
	"\n"
	"marker threat smoothed by 0.3 weight 0.25, drift 0.01 0.15\n";

/* Un domaine dont l'hote pousse deux compteurs; le reste est calcule. */
static const char *SONAR_DOMAIN =
	"marker pings\n"
	"marker losses\n"
	"marker ping = pings > 0\n"
	"marker strain = losses > 0, smoothed with half-life 2 seconds weight 0.4\n"
	"marker sweep = sum of pings over 20 seconds\n";

static const char *SONAR_RULES =
	"rule heard:\n"
	"  when ping above 0.5\n"
	"  then add 25 points\n"
	"  because \"ping\"\n"
	"rule converge:\n"
	"  when becomes sweep above 1.5\n"
	"  then flag on converge\n"
	"  because \"converge\"\n";

static const char *SQUAD_RULES =
	"rule contact:\n"
	"  when drone(any) state is engaged\n"
	"  then add 10 points\n"
	"  because \"un drone est au contact\"\n"
	"\n"
	"rule leader_down:\n"
	"  when becomes drone(role command) state is destroyed\n"
	"  then flag on regroup\n"
	"  because \"le chef est tombe\"\n"
	"\n"
	"rule wing_lost:\n"
	"  when becomes drone(any) state is destroyed\n"
	"  then flag on wing_lost\n"
	"  because \"un drone est perdu\"\n";

/*
 * A domain annotated for its host: `with` clauses carry the host's own derivations, `host` lines
 * its file-level lists, and `no restart` the drift policy. Slots: 0 kill-rate, 1 assault, 2 p1.hull,
 * 3 p2.hull.
 */
static const char *HOSTED_DOMAIN =
	"host cached-flags [regroup, withdraw, flank]\n"
	"host cached-directives []\n"
	"\n"
	"marker kill-rate smoothed by 0.10 weight 0.75 with from damage_per_player, as rate,\n"
	"                 window 4, full max_hits_per_second\n"
	"marker assault smoothed by 0.5, drift 0.02 1.0 no restart with from [kills, damage_dealt], as impulse\n"
	"\n"
	"kind pilot:\n"
	"  marker hull with from [hull_min], as raw\n"
	"entity p1 is pilot\n"
	"entity p2 is pilot\n";

static const char *HOSTED_RULES =
	"rule pressing:\n"
	"  when kill-rate high and pilot(any) hull above 0.5\n"
	"  then flag on regroup\n"
	"  because \"le joueur presse l'essaim\"\n";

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

	/* 6ter. Les LISTES: chaque flag et chaque directive du dernier tick, sans connaitre les noms. */
	char item[32] = { 0 };
	double listed = -1.0;
	int32_t directives = tw_engine_directive_count(engine, "subject-a");
	check(directives >= 1, "la directive est listee");
	check(tw_engine_directive_item(engine, "subject-a", 0, item, sizeof item, &listed) == 7,
	      "l'item rend la longueur du nom");
	check(strcmp(item, "backoff") == 0 && listed == 12.0, "nom et valeur traversent l'ABI");
	check(tw_engine_directive_item(engine, "subject-a", directives, item, sizeof item, &listed) == -1,
	      "un indice hors liste rend -1");
	check(item[0] == 0 && listed == 12.0, "chaine vide, valeur intacte");
	int32_t flags = tw_engine_flag_count(engine, "subject-a");
	int found = 0;
	for (int32_t i = 0; i < flags; i++) {
		check(tw_engine_flag_item(engine, "subject-a", i, item, sizeof item) > 0, "un flag a un nom");
		found |= strcmp(item, "alarm") == 0;
	}
	check(found, "`alarm` est dans la liste des flags");
	check(tw_engine_flag_count(engine, "jamais-vu") == -1, "un sujet inconnu rend -1");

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
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 0.3, -1.0) == -1, "poids negatif: refuse");
	check(tw_config_add_smoothed_marker(bad_cfg, "p", 0.3, 1.0) == 0, "les refus n'ont pas pris d'indice");
	check(!tw_config_track_drift(bad_cfg, 0, 0.01, 0.0, true), "lambda 0: refuse");
	check(!tw_config_track_drift(bad_cfg, 0, -0.01, 0.15, true), "delta negatif: refuse");
	check(!tw_config_set_score_alpha(bad_cfg, NAN), "score_alpha NaN: refuse");
	check(tw_config_set_score_alpha(bad_cfg, 0.5), "score_alpha 0.5: accepte");
	tw_config_free(bad_cfg);

	tw_engine_destroy(engine);

	/*
	 * 13. Le domaine DECLARE en texte: types, entites, valeurs categorielles. Un seul appel remplace
	 * la suite de tw_config_add_*, et le pack peut alors parler d'entites (`drone(any)`).
	 */
	printf("\n[13] configuration depuis un .domain\n");
	TwConfig *squad = tw_config_from_domain(SQUAD_DOMAIN, err, sizeof err);
	check(squad != NULL, "le domaine se lit");
	check(err[0] == '\0', "succes: l'erreur est une chaine vide");

	/* Les noms et les codes se resolvent UNE fois, au chargement. */
	int32_t alpha_state = tw_config_slot_index(squad, "alpha.state");
	int32_t bravo_state = tw_config_slot_index(squad, "bravo.state");
	int32_t charlie_state = tw_config_slot_index(squad, "charlie.state");
	int32_t threat = tw_config_slot_index(squad, "threat");
	printf("      emplacements: alpha.state=%d bravo.state=%d charlie.state=%d threat=%d\n",
	       alpha_state, bravo_state, charlie_state, threat);
	check(alpha_state == 0 && bravo_state == 2 && charlie_state == 4 && threat == 6,
	      "l'ordre des emplacements est l'ordre du fichier");
	int32_t engaged = tw_config_value_code(squad, bravo_state, "engaged");
	int32_t destroyed = tw_config_value_code(squad, alpha_state, "destroyed");
	check(engaged == 1 && destroyed == 2, "les codes sont les rangs dans l'ensemble de valeurs");
	check(tw_config_slot_index(squad, "delta.state") == -1, "emplacement inconnu: -1");
	check(tw_config_slot_index(squad, "state") == -1, "un marqueur de type seul n'est pas un emplacement");
	check(tw_config_value_code(squad, bravo_state, "fleeing") == -1, "valeur inconnue: -1");
	check(tw_config_value_code(squad, threat, "engaged") == -1, "emplacement numerique: -1");
	check(tw_config_value_code(squad, 99, "engaged") == -1, "indice hors domaine: -1");
	check(tw_config_slot_index(NULL, "threat") == -1, "config NULL: -1");
	check(tw_config_add_marker(squad, "extra") == -1, "un domaine ne prend pas de marqueur en plus");

	TwEngine *director = tw_engine_create(squad, SQUAD_RULES, err, sizeof err);
	printf("      compilation du pack a selecteurs -> %s\n", director ? "ok" : err);
	check(director != NULL, "les selecteurs compilent contre le domaine");

	/* Le meme pack contre un config construit a la main: pas de domaine, pas de selecteur. */
	TwConfig *hand = tw_config_new();
	tw_config_add_marker(hand, "threat");
	TwEngine *no_domain = tw_engine_create(hand, SQUAD_RULES, err, sizeof err);
	check(no_domain == NULL, "sans domaine, un selecteur est refuse");
	check(strstr(err, "domain") != NULL, "et l'erreur dit qu'il faut un domaine");
	check(tw_config_slot_index(hand, "threat") == -1, "un config a la main n'a pas d'emplacements nommes");
	tw_config_free(hand);
	tw_config_free(squad);

	/* On pousse TOUS les emplacements, a chaque tick, dans l'ordre des emplacements. */
	double squad_values[7] = { 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.2 };
	TwVerdict sv = { 0 };
	check(tw_engine_ingest(director, "escouade", 0, squad_values, 7, &sv), "tick de patrouille accepte");
	check(sv.fired == 0, "tout le monde patrouille: rien ne tire");

	squad_values[bravo_state] = (double)engaged;
	tw_engine_ingest(director, "escouade", 1, squad_values, 7, &sv);
	check(sv.fired == 1 && sv.bonus == 10.0, "un drone engage: `contact` tire");
	char squad_why[512] = { 0 };
	tw_engine_why(director, "escouade", squad_why, sizeof squad_why);
	printf("      provenance: %s\n", squad_why);
	check(strstr(squad_why, "matched bravo.state") != NULL, "la provenance nomme l'entite engagee");
	check(strstr(squad_why, "engaged") != NULL, "et la valeur, pas son code");

	squad_values[alpha_state] = (double)destroyed;
	tw_engine_ingest(director, "escouade", 2, squad_values, 7, &sv);
	check(tw_engine_has_flag(director, "escouade", "regroup"), "le chef tombe: `regroup` est leve");
	check(tw_engine_has_flag(director, "escouade", "wing_lost"), "et `wing_lost` aussi");
	check(sv.flags == 2, "deux flags sur ce tick");
	tw_engine_why(director, "escouade", squad_why, sizeof squad_why);
	printf("      provenance: %s\n", squad_why);
	check(strstr(squad_why, "alpha.state is destroyed") != NULL, "la provenance nomme l'entite tombee");

	tw_engine_ingest(director, "escouade", 3, squad_values, 7, &sv);
	check(!tw_engine_has_flag(director, "escouade", "regroup"), "un front ne tire qu'une fois");

	/* Les refus: un code hors de l'ensemble ne correspondrait a aucune valeur. */
	double bad_code[7] = { 3.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.2 };
	check(!tw_engine_ingest(director, "autre", 4, bad_code, 7, NULL), "code hors ensemble: refuse");
	bad_code[0] = 0.5;
	check(!tw_engine_ingest(director, "autre", 4, bad_code, 7, NULL), "code non entier: refuse");
	bad_code[0] = -1.0;
	check(!tw_engine_ingest(director, "autre", 4, bad_code, 7, NULL), "code negatif: refuse");
	check(!tw_engine_verdict(director, "autre", &sv), "et les refus n'ont pas cree le sujet");
	tw_engine_destroy(director);

	/* Un texte fautif: NULL, et un message qui donne la ligne. */
	memset(err, 'x', sizeof err);
	TwConfig *broken = tw_config_from_domain("kind drone:\n  marker state is one of [a, b]\n\n"
						 "entity d1 is tank\n",
						 err, sizeof err);
	printf("      domaine fautif -> \"%s\"\n", err);
	check(broken == NULL, "un type inconnu est refuse");
	check(strstr(err, "tank") != NULL && strstr(err, "line 4") != NULL,
	      "l'erreur nomme le type fautif et sa ligne");
	memset(err, 'x', sizeof err);
	check(tw_config_from_domain(NULL, err, sizeof err) == NULL && err[0] != 'x' && strlen(err) > 0,
	      "texte NULL: refuse, avec un message");
	char tiny_err[6];
	memset(tiny_err, 'x', sizeof tiny_err);
	check(tw_config_from_domain("kind", tiny_err, sizeof tiny_err) == NULL &&
		      tiny_err[sizeof tiny_err - 1] == '\0',
	      "petit tampon: tronque et termine");

	/*
	 * 14. Les METADONNEES DE L'HOTE: ses derivations (`from`, `as`, `window`, `full`) et ses listes
	 * (`cached-flags`) vivent dans le .domain, a cote des marqueurs qu'elles alimentent. Le coeur
	 * les garde telles quelles et ne les lit jamais; l'hote les relit ici, sans parseur a lui.
	 */
	printf("\n[14] metadonnees de l'hote\n");
	TwConfig *hosted = tw_config_from_domain(HOSTED_DOMAIN, err, sizeof err);
	check(hosted != NULL, "le domaine annote se lit");
	int32_t kill_rate = tw_config_slot_index(hosted, "kill-rate");
	char meta[64];
	int32_t len = tw_config_slot_meta(hosted, kill_rate, "as", meta, sizeof meta);
	check(len == 4 && strcmp(meta, "rate") == 0, "`as` se lit d'un appel");
	tw_config_slot_meta(hosted, kill_rate, "window", meta, sizeof meta);
	check(strcmp(meta, "4") == 0, "un nombre se lit sous sa forme courte");
	tw_config_slot_meta(hosted, kill_rate, "full", meta, sizeof meta);
	check(strcmp(meta, "max_hits_per_second") == 0, "`full` aussi");
	printf("      kill-rate: as=rate window=4 full=%s\n", meta);
	check(tw_config_slot_meta(hosted, kill_rate, "smooth", meta, sizeof meta) == -1 && meta[0] == '\0',
	      "une cle absente: -1 et une chaine vide");

	int32_t assault = tw_config_slot_index(hosted, "assault");
	int32_t sources = tw_config_slot_meta_count(hosted, assault, "from");
	check(sources == 2, "une liste se compte");
	printf("      assault.from:");
	for (int32_t i = 0; i < sources; i++) {
		tw_config_slot_meta_item(hosted, assault, "from", i, meta, sizeof meta);
		printf(" %s", meta);
	}
	printf("\n");
	tw_config_slot_meta_item(hosted, assault, "from", 1, meta, sizeof meta);
	check(strcmp(meta, "damage_dealt") == 0, "et se lit element par element, sans decoupage");
	check(tw_config_slot_meta_item(hosted, assault, "from", 2, meta, sizeof meta) == -1,
	      "un indice hors liste: -1");
	tw_config_slot_meta(hosted, assault, "from", meta, sizeof meta);
	check(strcmp(meta, "kills,damage_dealt") == 0, "ou d'un bloc, separee par des virgules");

	int32_t p2_hull = tw_config_slot_index(hosted, "p2.hull");
	tw_config_slot_meta(hosted, p2_hull, "as", meta, sizeof meta);
	check(strcmp(meta, "raw") == 0, "une entite expose les metadonnees du marqueur de son type");

	int32_t cached = tw_config_host_meta_count(hosted, "cached-flags");
	check(cached == 3, "les listes de niveau domaine se comptent aussi");
	printf("      cached-flags:");
	for (int32_t i = 0; i < cached; i++) {
		tw_config_host_meta_item(hosted, "cached-flags", i, meta, sizeof meta);
		printf(" %s", meta);
	}
	printf("\n");
	check(strcmp(meta, "flank") == 0, "le dernier flag est `flank`");
	check(tw_config_host_meta_count(hosted, "cached-directives") == 0, "une liste vide compte 0");

	char cut_meta[8];
	memset(cut_meta, 'x', sizeof cut_meta);
	int32_t whole = tw_config_slot_meta(hosted, kill_rate, "from", cut_meta, sizeof cut_meta);
	check(whole == (int32_t)strlen("damage_per_player") && cut_meta[sizeof cut_meta - 1] == '\0',
	      "petit tampon: tronque, termine, et le retour donne la longueur entiere");
	check(tw_config_host_meta(hosted, "cached-flags", NULL, 0) == (int32_t)strlen("regroup,withdraw,flank"),
	      "tampon NULL: on mesure");
	check(tw_config_slot_meta(NULL, 0, "as", meta, sizeof meta) == -1, "config NULL: -1");
	check(tw_config_host_meta_count(hosted, NULL) == -1, "cle NULL: -1");

	TwEngine *hosted_engine = tw_engine_create(hosted, HOSTED_RULES, err, sizeof err);
	check(hosted_engine != NULL, "les metadonnees ne genent pas la compilation");
	tw_engine_destroy(hosted_engine);
	tw_config_free(hosted);

	/*
	 * 15. Les MARQUEURS CALCULES: l'hote pousse ses compteurs bruts, le domaine derive le reste
	 * (une impulsion `> 0`, un compte sur une duree). Ils ne sont pas des emplacements: le tableau
	 * pousse a la taille de tw_config_slot_count, et leurs indices suivent.
	 */
	printf("\n[15] marqueurs calcules\n");
	TwConfig *sonar = tw_config_from_domain(SONAR_DOMAIN, err, sizeof err);
	check(sonar != NULL, "le domaine calcule se lit");
	int32_t pushed = tw_config_slot_count(sonar);
	check(pushed == 2, "deux emplacements pousses (pings, losses)");
	int32_t ping = tw_config_slot_index(sonar, "ping");
	int32_t sweep = tw_config_slot_index(sonar, "sweep");
	check(ping == 2 && sweep == 4, "les marqueurs calcules suivent les emplacements pousses");
	char name[32];
	check(tw_config_slot_name(sonar, 0, name, sizeof name) == 5 && strcmp(name, "pings") == 0,
	      "le nom d'un emplacement pousse");
	check(tw_config_slot_name(sonar, sweep, name, sizeof name) == 5 && strcmp(name, "sweep") == 0,
	      "et celui d'un marqueur calcule");
	int32_t total = 0;
	while (tw_config_slot_name(sonar, total, NULL, 0) >= 0) total++;
	check(total == 5, "de 0 a -1, on enumere tous les marqueurs");
	check(tw_config_slot_name(sonar, 99, name, sizeof name) == -1 && name[0] == '\0',
	      "indice hors domaine: -1 et une chaine vide");
	check(tw_config_slot_count(NULL) == -1, "config NULL: -1");
	TwEngine *sonar_engine = tw_engine_create(sonar, SONAR_RULES, err, sizeof err);
	check(sonar_engine != NULL, "le pack lit les marqueurs calcules comme les autres");
	double two_pings[2] = {2.0, 0.0};
	double none[2] = {0.0, 0.0};
	double five[5] = {0, 0, 0, 0, 0};
	check(!tw_engine_ingest(sonar_engine, "patrol", 1, five, 5, NULL),
	      "un tableau de la taille de tous les marqueurs est refuse");
	check(tw_engine_ingest(sonar_engine, "patrol", 1, none, 2, NULL), "deux valeurs: accepte");
	check(tw_engine_marker(sonar_engine, "patrol", ping) == 0.0, "sans ping, ping = pings > 0 vaut 0");
	TwVerdict sonar_v = { 0 };
	check(tw_engine_ingest(sonar_engine, "patrol", 2, two_pings, 2, &sonar_v), "deux pings");
	printf("      ping=%.0f sweep=%.0f score=%.1f\n", tw_engine_marker(sonar_engine, "patrol", ping),
	       tw_engine_marker(sonar_engine, "patrol", sweep), sonar_v.score);
	check(tw_engine_marker(sonar_engine, "patrol", ping) == 1.0, "ping = pings > 0 vaut 1");
	check(tw_engine_marker(sonar_engine, "patrol", sweep) == 2.0, "sweep compte les deux pings");
	check(tw_engine_has_flag(sonar_engine, "patrol", "converge"), "deux pings en 20 s: converge (front)");
	n = tw_engine_why(sonar_engine, "patrol", why, sizeof why);
	printf("      why: %s\n", why);
	check(n > 0 && strstr(why, "sweep = sum of pings over 20 seconds = 2") != NULL,
	      "l'explication imprime la derivation lue");
	check(tw_engine_ingest(sonar_engine, "patrol", 3, two_pings, 2, NULL), "deux pings de plus");
	check(tw_engine_marker(sonar_engine, "patrol", sweep) == 4.0, "sweep compte les quatre pings");
	check(!tw_engine_has_flag(sonar_engine, "patrol", "converge"), "pas de nouveau front");
	tw_engine_destroy(sonar_engine);
	tw_config_free(sonar);

	printf("\n%s (%d echec%s)\n", failures ? "ECHEC" : "TOUT PASSE", failures,
	       failures == 1 ? "" : "s");
	return failures ? 1 : 0;
}
