//! Les objets sont fabriqués ici, un par format, avec les mêmes symboles.

use super::*;
use object::write::{Object, StandardSection, Symbol, SymbolSection};
use object::{Architecture, BinaryFormat, Endianness, SymbolFlags, SymbolKind, SymbolScope};

const FORMATS: [(Format, BinaryFormat); 3] = [
    (Format::Elf, BinaryFormat::Elf),
    (Format::MachO, BinaryFormat::MachO),
    (Format::Coff, BinaryFormat::Coff),
];

/// Un objet qui définit `defs` et référence `undefs`.
fn objet(format: BinaryFormat, defs: &[&str], undefs: &[&str]) -> Vec<u8> {
    let mut o = Object::new(format, Architecture::X86_64, Endianness::Little);
    let texte = o.section_id(StandardSection::Text);
    let mut ajouter = |nom: &str, section| {
        o.add_symbol(Symbol {
            name: nom.as_bytes().to_vec(),
            value: 0,
            size: 0,
            kind: SymbolKind::Text,
            scope: match section {
                SymbolSection::Undefined => SymbolScope::Unknown,
                _ => SymbolScope::Dynamic,
            },
            weak: false,
            section,
            flags: SymbolFlags::None,
        });
    };
    for d in defs {
        ajouter(d, SymbolSection::Section(texte));
    }
    for u in undefs {
        ajouter(u, SymbolSection::Undefined);
    }
    o.append_section_data(texte, &[0xc3; 16], 16);
    o.write().unwrap()
}

fn isole(format: Format, d: &mut [u8]) -> R<Vec<Vec<u8>>> {
    renommer(format, d, b"Tw", &[b"tw_".to_vec()])
}

/// Les noms de l'objet, le `_` des noms C de Mach-O compris : définis, puis indéfinis.
fn noms(format: Format, d: &[u8]) -> (Vec<String>, Vec<String>) {
    let lu = lire(format, d).unwrap();
    let tri = |f: fn(&Sym) -> bool| {
        let mut v: Vec<String> = lu
            .syms
            .iter()
            .filter(|s| f(s))
            .map(|s| String::from_utf8(s.name.clone()).unwrap())
            .collect();
        v.sort();
        v
    };
    (tri(|s| s.global_def), tri(|s| s.undef))
}

/// La façade garde son nom, tout le reste de ce que l'objet définit prend l'étiquette, et ce qu'il
/// attend de l'hôte ne bouge pas. Un nom court (en ligne dans COFF) et un long (table des chaînes).
#[test]
fn seule_la_facade_garde_son_nom() {
    for (format, bin) in FORMATS {
        let avant = objet(
            bin,
            &["tw_engine_create", "rust_eh_personality", "abc"],
            &["memcpy"],
        );
        let mut apres = avant.clone();
        let gardes = isole(format, &mut apres).unwrap();
        let p = if format == Format::MachO { "_" } else { "" };
        assert_eq!(gardes, [format!("{p}tw_engine_create").into_bytes()]);

        let mut attendu = vec![format!("{p}tw_engine_create")];
        for n in ["rust_eh_personality", "abc"] {
            attendu.push(format!("Tw{}", &format!("{p}{n}")[2..]));
        }
        attendu.sort();
        assert_eq!(
            noms(format, &apres),
            (attendu, vec![format!("{p}memcpy")]),
            "{bin:?}"
        );
        // Sur place : même taille, et seuls les deux premiers octets des deux noms renommés.
        assert_eq!(avant.len(), apres.len());
        let changes = avant.iter().zip(&apres).filter(|(a, b)| a != b).count();
        assert!((1..=4).contains(&changes), "{bin:?} : {changes} octets");
    }
}

/// Une référence indéfinie à un symbole Rust se lierait à la std de l'hôte : refusée, nommée.
#[test]
fn une_reference_a_un_symbole_rust_est_refusee() {
    for (format, bin) in FORMATS {
        for rust in ["_ZN4core9panicking5panicE", "_RNvCs1234_4core5panic"] {
            let e = isole(format, &mut objet(bin, &["tw_a"], &[rust])).unwrap_err();
            assert!(e.contains(rust), "{bin:?} : {e}");
        }
    }
}

/// Un renommage qui heurte un nom présent, ou deux qui se confondent, arrêtent l'outil.
#[test]
fn un_renommage_ambigu_est_refuse() {
    for (format, bin) in FORMATS {
        // Mach-O ôte `_` et la première lettre, les autres les deux premières lettres.
        let (un, deux) = ("abxxxxxxxxxx", "acxxxxxxxxxx");
        let confondus = if format == Format::MachO {
            ["abxxxxxxxxxx", "bbxxxxxxxxxx"]
        } else {
            [un, deux]
        };
        let e = isole(format, &mut objet(bin, &confondus, &[])).unwrap_err();
        assert!(e.contains("même nom"), "{bin:?} : {e}");
    }
    let mut elf = objet(BinaryFormat::Elf, &["abxxxxxxxxxx", "Twxxxxxxxxxx"], &[]);
    let e = isole(Format::Elf, &mut elf).unwrap_err();
    assert!(e.contains("existe déjà") || e.contains("même nom"), "{e}");
    let e = isole(Format::Elf, &mut objet(BinaryFormat::Elf, &["ab"], &[])).unwrap_err();
    assert!(e.contains("trop court"), "{e}");
}

/// La table des chaînes partage les fins de noms : renommer `xmemcpy_long` changerait le
/// `memcpy_long` attendu de l'hôte. La relecture le voit.
#[test]
fn un_nom_partage_dans_la_table_des_chaines_est_refuse() {
    let mut d = objet(BinaryFormat::Elf, &["xmemcpy_long"], &["memcpy_long"]);
    let lu = lire(Format::Elf, &d).unwrap();
    let at = |n: &str| lu.syms.iter().find(|s| s.name == n.as_bytes()).unwrap().at;
    assert_eq!(at("memcpy_long"), at("xmemcpy_long") + 1, "fin partagée");
    let e = isole(Format::Elf, &mut d).unwrap_err();
    assert!(e.contains("partagé"), "{e}");
}

#[test]
fn une_section_ne_change_qu_apres_sa_famille() {
    assert!(section_sure(b".text._ZN3foo", b".text.TwN3foo"));
    assert!(section_sure(b".text$abc", b".text$Twc"));
    assert!(!section_sure(b".text._ZN3foo", b".teTw._ZN3foo"));
    assert!(!section_sure(b"abc", b"Twc"));
}

/// L'archive écrite porte un index qui cite la façade, et son seul objet se retrouve.
#[test]
fn l_archive_ecrite_indexe_la_facade() {
    for (format, bin) in FORMATS {
        let mut d = objet(bin, &["tw_a", "autre"], &[]);
        let gardes = isole(format, &mut d).unwrap();
        let archive = ecrire_archive(format, d, "/x/libtw_ffi.a").unwrap();
        verifier_index(&archive, &gardes).unwrap();
        let e = verifier_index(&archive, &[b"tw_absent".to_vec()]).unwrap_err();
        assert!(e.contains("tw_absent"), "{e}");
        // Ce n'est pas une sortie de rustc : aucun membre `.rcgu.o`.
        assert!(objet_de_code(&archive).unwrap_err().contains("0 objets"));
    }
}

/// Un module wasm réduit à sa section « linking » : `(genre, drapeaux, nom)` par symbole.
fn wasm_de(syms: &[(u8, u8, &str)]) -> Vec<u8> {
    let taille = |n: usize| u8::try_from(n).ok().filter(|n| *n < 0x80).unwrap();
    let mut table = vec![taille(syms.len())];
    for &(genre, drapeaux, nom) in syms {
        table.extend([genre, drapeaux]);
        if genre != 1 {
            table.push(0); // index
        }
        if genre != 3 {
            table.push(taille(nom.len()));
            table.extend(nom.as_bytes());
        }
        if genre == 1 {
            table.extend([0, 0, 4]); // segment, décalage, taille
        }
    }
    let mut section = vec![7];
    section.extend(b"linking");
    section.extend([2, 8, taille(table.len())]);
    section.extend(table);
    let mut m = b"\0asm\x01\0\0\0".to_vec();
    m.extend([0, taille(section.len())]);
    m.extend(section);
    m
}

const WASM: [(u8, u8, &str); 5] = [
    (0, 0x00, "tw_version"),
    (0, 0x00, "rust_panic"),
    (1, 0x01, "DATA"),    // faible
    (0, 0x50, "env_log"), // indéfini, nom explicite
    (3, 0x02, ""),        // section, déjà locale
];

/// En wasm le renommage est inutile : tout ce qui n'est pas la façade devient local, sur place.
#[test]
fn en_wasm_seule_la_facade_reste_visible() {
    let avant = wasm_de(&WASM);
    let mut apres = avant.clone();
    let r = wasm::localiser(&mut apres, &[b"tw_".to_vec()]).unwrap();
    assert_eq!(
        (r.locaux, r.gardes, r.indefinis),
        (2, vec![b"tw_version".to_vec()], vec![b"env_log".to_vec()])
    );
    let mut attendu = WASM;
    attendu[1].1 = 0x02;
    attendu[2].1 = 0x02;
    assert_eq!(apres, wasm_de(&attendu));

    let mut local = wasm_de(&[(0, 0x02, "tw_version")]);
    let e = wasm::localiser(&mut local, &[b"tw_".to_vec()])
        .err()
        .unwrap();
    assert!(e.contains("tw_version est local"), "{e}");
}

/// Un fichier coupé n'importe où est une erreur, jamais une panique ni un succès partiel muet.
#[test]
fn un_fichier_tronque_ne_fait_pas_paniquer() {
    for (format, bin) in FORMATS {
        let d = objet(bin, &["tw_a", "rust_eh_personality"], &["memcpy"]);
        for n in 0..d.len() {
            let _ = lire(format, &d[..n]);
        }
    }
    let d = wasm_de(&WASM);
    for n in 0..d.len() {
        assert!(
            wasm::localiser(&mut d[..n].to_vec(), &[b"tw_".to_vec()]).is_err(),
            "{n} octets sur {}",
            d.len()
        );
    }
}
