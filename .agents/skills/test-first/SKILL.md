---
name: test-first
description: Test d'abord (TDD) pour Thalweg - coeur Rust deterministe (tw-core), langages .domain et .rules (tw-lang), domaines gambling, fraud et markers, ABI C (tw-ffi), Director WASM (tw-wasm). A utiliser pour ajouter ou changer une primitive, une construction du DSL, un domaine ou une fonction de l'ABI, optimiser l'evaluateur, corriger un bug ou une entree de docs/improvements.md, executer un pas plan/NN-*.md, ou quand l'utilisateur dit "test d'abord", "TDD", "test-first", "ecris les tests avant". Fait ecrire le test avant le code, le voir echouer pour la bonne raison, puis ecrire le minimum, en respectant la pyramide unitaire, integration, fonctionnel et sans reecrire les digests de determinisme pour cacher une regression. Ne pas l'utiliser pour une doc seule, un bench ou lancer la demo.
---

# Test d'abord, pas a pas

Pour chaque pas : decrire le comportement attendu par un test, le voir echouer pour la bonne raison,
puis ecrire le minimum de code qui le fait passer. Une propriete passe avant toutes les autres :
meme entree, meme sortie, au bit pres. Le backtest EST le moteur de production rejoue ; un
changement silencieux invalide toutes les mesures passees.

## Ou lire quoi

Seulement les sections utiles au pas en cours.

| Sujet | Comportement attendu, pieges |
|---|---|
| Regles `.rules` | `docs/rules-dsl.md` |
| Domaines `.domain` | `docs/entities.md`, `docs/computed-markers.md` |
| ABI C | `crates/tw-ffi/include/tw_thalweg.h` : l'en-tete est le contrat |
| Director WASM | l'en-tete de `crates/tw-wasm/src/director.rs` |
| Defauts connus | `docs/improvements.md` |
| Optimisation | `docs/bench-results.md` |

## Respecter la pyramide

Beaucoup de tests unitaires, moins d'integration, tres peu de fonctionnels. Chaque regle se prouve
a l'etage le plus BAS qui peut la prouver ; l'etage du dessus ne verifie que ce que celui du
dessous ne voit pas.

| Etage | Ce qu'il prouve | Combien, par pas | Dans ce depot |
|---|---|---|---|
| **Fonctionnel** (sommet) | Ce qu'un hote obtient, de bout en bout | 0 ou 1, si le pas ouvre ou change un usage | Pack livre rejoue sur des profils synthetiques ; `smoke.c` lie a la bibliotheque statique |
| **Integration** (milieu) | Le branchement : routage, etat, fermeture des jours, pack compile dans un domaine, passage de l'ABI | Quelques-uns, un par branchement | `Engine` + un `Domain`, `.domain` + `.rules`, appels `tw_*` depuis Rust |
| **Unitaire** (base) | La regle : calcul, bornes, grammaire, evaluation, refus | La majorite : nominal, bornes, erreurs | Primitive seule, ou texte court lu, resolu ou evalue sur un contexte factice |

- **Ordre d'ecriture.** Si le pas change un usage, ecrire d'abord son test fonctionnel : il reste
  rouge pendant que l'on descend, et son vert clot le pas. Puis, regle par regle, l'unitaire (rouge,
  vert), puis l'integration qui la branche.
- **Construction du DSL** : elle traverse les couches. Unitaires dans `parser`, `resolve` et `eval`
  (et `lexer` si un mot est nouveau), puis UN test d'integration dans un domaine.
- **Pas de doublon.** Les bornes se testent en unitaire ; l'ABI prend un seul cas pour prouver
  qu'elle transmet, pas toute la table. Ses propres refus (pointeur nul, index hors bornes, tampon
  trop court) se testent chez elle.
- **Un bug trouve en haut redescend** : un defaut vu par un hote se reproduit a l'etage le plus bas
  qui le montre, avec le plus petit flux possible.
- Un calcul pur n'a pas de test d'integration, un pas interne n'a pas de test fonctionnel : le
  dire, ne pas en fabriquer pour remplir un etage.

Les digests de determinisme sont a cote de la pyramide : ils disent que quelque chose a bouge, pas
quoi. Ils ne remplacent aucun test.

## Choisir le modele

| Ce qui change | Etage | Modele a suivre |
|---|---|---|
| Primitive du coeur (EMA, derive, fusion, bandes) | Unitaire | `mod tests` de `tw-core/src/ema.rs` ; `tw-core/tests/core.rs` |
| Grammaire `.rules` | Unitaire | `parses_existential_window` (`tw-lang/src/parser.rs`) |
| Noms, types, selecteurs | Unitaire | `selector_errors_name_what_is_wrong_and_where` (`tw-lang/src/resolve.rs`) |
| Semantique d'une regle | Unitaire | `Toy` et `pack` (`tw-lang/src/eval.rs`) |
| Grammaire `.domain`, refus avec sa ligne | Unitaire | `assert_fails` (`tw-lang/src/domain_spec.rs`) |
| Selecteurs d'entites dans le temps | Integration | `the_three_drone_timeline` (`tw-lang/tests/entity_selectors.rs`) |
| Routage, `flush`, `advance_to` | Integration | `Tally` (`tw-core/tests/engine.rs`) |
| Domaine a marqueurs | Integration | `config`, `computed_domain` (`tw-markers/src/lib.rs`) |
| Domaine jeu ou fraude | Integration | `daily`, `bet` (`tw-gambling/tests/engine.rs`) ; `run_dsl` (`tw-fraud/src/domain.rs`) |
| ABI C | Integration | `two_marker_engine`, `squad_config` (`tw-ffi/src/lib.rs`) |
| Director WASM | Integration | `director` (`tw-wasm/src/director.rs`) |
| Packs et exemples livres | Fonctionnel | `tw-connectors/tests/dsl_packs.rs`, `tw-markers/tests/domain_examples.rs` |
| Ce que voit un hote C | Fonctionnel | `tw-ffi/tests/smoke.c`, lance par `smoke.rs` |
| Determinisme au bit pres | Digest | `tw-lang/tests/determinism_golden.rs` (evaluateur) ; `tw-core/tests/engine_replay_golden.rs` (moteur, fusion, derive, EMA) |

Chemins relatifs a `crates/`.

## Le deroule

1. **Cadrer.** Le comportement en 3 a 5 points, ce que le pas ne fait pas, et si les digests doivent
   bouger (par defaut : non). Relever les echecs deja presents (`cargo test --workspace` et
   `git status` avant de toucher au code), pour ne pas les confondre avec les siens.
2. **Ecrire les tests**, repartis selon la pyramide : annoncer combien par etage et pourquoi. Pour un
   bug : un test de non-regression qui echoue sur le code actuel.
3. **Voir ROUGE.** Lancer le seul test vise. Il doit echouer sur son ASSERTION. En Rust, une erreur
   de compilation n'est pas un rouge : poser d'abord la signature avec un corps neutre ou `todo!()`,
   puis relancer. Un test qui passe d'emblee ne prouve rien : le corriger, ou dire que le
   comportement existait deja.
4. **Ecrire le minimum** qui fait passer le test. Reprendre en 2 pour la regle suivante.
5. **Voir VERT.** Le test vise, puis la crate, puis tout le workspace : `tw-core` et `tw-lang`
   portent toutes les autres (seul le test fonctionnel du pas peut rester rouge, jusqu'a la derniere
   regle). On corrige le code, pas le test ; si un test existant doit changer, dire quel
   comportement change et pourquoi.
6. **Nettoyer**, tests au vert : `cargo fmt --all`, puis clippy. Aucune alerte.
7. **Rendre compte** : tests ajoutes ou changes PAR ETAGE, commandes et resultats reels, digests
   intacts ou non, ce qui n'est pas couvert et pourquoi. Tenir la doc du sujet ; une entree corrigee
   de `docs/improvements.md` passe dans "Closed".

Une optimisation ou un remaniement pur n'a pas de rouge : verifier d'abord que des tests verts et un
digest couvrent le chemin, sinon ecrire le test manquant sur le code ACTUEL. Un pas de pur
echafaudage n'en a pas non plus : `cargo check` suffit, le dire.

## Commandes

Depuis la racine du depot :

```sh
cargo test -p tw-lang eval::tests                        # un module
cargo test -p tw-core a_nan_alpha_is_rejected            # un test, par un bout de son nom
cargo test -p tw-lang --test determinism_golden          # digest de l'evaluateur
cargo test -p tw-core --test engine_replay_golden        # digest du moteur
cargo test -p tw-ffi --test smoke -- --nocapture         # l'ABI vue du C

# avant de rendre
cargo fmt --all && cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
cargo build -p tw-wasm --target wasm32-unknown-unknown   # si tw-wasm ou une crate dont il depend change
```

- Verifier que le filtre a trouve quelque chose : `0 passed` avec tout en `filtered out` est un
  filtre faux, pas un vert.
- Aucune CI dans ce depot : ces commandes sont le seul garde-fou.

## Digests de determinisme

`TW_BLESS=1` reecrit la reference dans `tests/testdata/` : le test passe alors quoi que fasse le code.

- Un digest qui bouge sans avoir ete annonce est une regression. Chercher la cause, ne pas benir.
- Benir seulement un changement de comportement voulu, apres avoir dit a l'utilisateur ce qui change
  et obtenu son accord. Une reference a la fois, jamais avec `--workspace` :
  `TW_BLESS=1 cargo test -p tw-lang --test determinism_golden`.
- Relire le diff (seules les lignes attendues bougent), puis relancer SANS `TW_BLESS`.
- Le digest de l'evaluateur couvre aussi le texte des explications. Si seul le texte change, prouver
  que les decisions (bonus, amortissement, flags, regles declenchees) n'ont pas bouge.
- Une construction nouvelle s'ajoute a la FIN de la matrice, pour que les lignes existantes restent
  identiques.

## Pieges de ce depot

- **NaN et infini** : ni preuve, ni etat empoisonne. Tester la valeur fautive, puis que la suivante,
  saine, est bien prise en compte.
- **Fenetres** : premier tick, borne exacte, un de plus. Un front au bord, une duree imbriquee dans
  une autre et un pack plus long que la fenetre gardee ont deja donne des bugs.
- **Cadence** : une regle en duree donne le meme resultat a 1 Hz et a 8 Hz ; le tester.
- **Temps** : horodatages ecrits en dur, jamais d'horloge. Couvrir l'evenement en retard, l'egalite et
  les jours vides.
- **Aleatoire** : generateur a graine fixe, comme `Rng` dans `engine_replay_golden.rs`.
- **Ordre** : aucune sortie ne depend du parcours d'une `HashMap`.
- **Flottants** : `to_bits` quand on affirme le determinisme, une tolerance quand on affirme un calcul.
- **Refus** : verifier le texte de l'erreur et sa ligne, pas seulement `is_err()`, sinon le test passe
  pour une autre faute.
- **Explication** : tester aussi `why`, regles, flags et directives. Un score juste avec une
  explication fausse est un bug.
- **ABI** : une fonction `tw_*` ajoutee ou changee met a jour l'en-tete, les tests Rust et `smoke.c`
  ensemble. Aucune panique ne traverse la frontiere. `smoke.rs` passe au vert sans rien prouver s'il
  ne trouve pas de compilateur C : lire sa sortie.
- **Jumeaux** : `Director` (tw-wasm) refuse et rend ce que `tw-ffi` refuse et rend. Un comportement
  change chez l'un se teste chez l'autre.
- **Frontieres** : `tw-core` ignore paris, jours et indicateurs. `tw-core` et `tw-lang` restent sans
  E/S ni dependance ; ne pas en ajouter une pour un test sans demander.
- **Donnees** : synthetiques seulement. Donnees reelles, packs et seuils calibres restent dans le
  depot prive, y compris dans les tests.

## Forme des tests

- `#[cfg(test)] mod tests` en bas du module ; `crates/<crate>/tests/` pour ce qui passe par l'API
  publique.
- Nom en anglais, comme le code, en phrase qui dit la regle :
  `a_time_window_truncated_by_the_cap_does_not_cover_its_span`, pas `test_window_2`.
- Un commentaire dit POURQUOI la regle existe quand le nom ne suffit pas. Jamais de tiret cadratin
  ni demi-cadratin.
- Un test, une regle ; aucun ordre entre tests, aucune variable d'environnement modifiee (ils
  tournent en parallele dans le meme processus).
- Tester la regle, pas le reglage : les poids et seuils par defaut ne sont pas calibres et peuvent
  bouger. Fixer ses valeurs dans le test, ou verifier une relation (plus tot, plus haut, jamais
  au-dela).

## Ce qui ne se teste pas

- La **pertinence clinique** : les donnees synthetiques valident la logique, pas le bien-fonde. Ne
  jamais annoncer un seuil "valide" parce que ses tests passent.
- La **performance** : `cargo bench -p tw-lang`, resultat note dans `docs/bench-results.md`. Pas
  d'assertion sur un temps dans un test.
- Le **ressenti en jeu** : il se juge chez l'hote. Le lister comme "a verifier chez l'hote".

## Avant de rendre

- [ ] Tests ecrits avant le code, rouges sur leur assertion
- [ ] Pyramide tenue : base unitaire la plus large, aucun cas rejoue a deux etages
- [ ] Minimum ecrit, workspace vert, aucun echec nouveau par rapport au depart
- [ ] Digests intacts, ou benis avec accord et diff relu
- [ ] Ni horloge, ni hasard sans graine, ni reseau, ni donnee reelle
- [ ] ABI touchee : en-tete, tests Rust, `smoke.c` et `Director` d'accord
- [ ] fmt puis clippy, sans alerte
- [ ] Compte rendu : par etage, commandes, resultats, non couvert
