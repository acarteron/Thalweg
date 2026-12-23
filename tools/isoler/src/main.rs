//! isoler : rend privée la std qu'embarque une archive statique Rust, pour que deux archives et leur hôte Rust se lient
//! ensemble.
//!
//! Une archive `staticlib` porte sa propre copie de std. Liée dans un hôte Rust, ses symboles heurtent ceux de la std de
//! l'hôte (`rust_eh_personality`, `__rust_alloc`...), ou pire, s'y substituent. Compilée en fat LTO, une unité de code
//! et panic=abort, l'archive n'a plus qu'un objet de code, plus les membres de `compiler_builtins` que l'hôte fournit
//! déjà. `isoler` garde cet objet seul et y rend privé tout symbole défini hors de la façade C (`--garde tw_`) :
//!
//! - ELF, Mach-O et COFF : renommé sur place, à la même longueur, ses deux premiers octets remplacés par l'étiquette de
//!   la bibliothèque (`--tag Tw`). Le symbole reste global mais ne peut plus rien rencontrer : deux bibliothèques ont
//!   deux étiquettes. Ces formats imposent l'ordre de leurs symboles locaux, le renommage n'y touche pas.
//! - wasm : rendu local, sur place.
//!
//! Chaque écriture est relue et comparée à ce qu'elle devait donner ; un nom partagé par la table des chaînes avec un
//! autre, un renommage qui heurterait un nom existant ou une référence indéfinie à un symbole Rust arrêtent l'outil.
//!
//! Usage : isoler ENTREE SORTIE --tag Tw --garde tw_ [--garde ...]

mod coff;
mod elf;
mod macho;
mod octets;
#[cfg(test)]
mod tests;
mod wasm;

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::process::ExitCode;

use ar_archive_writer::{
    ArchiveKind, DEFAULT_OBJECT_READER, NewArchiveMember, write_archive_to_stream,
};
use object::FileKind;
use object::read::archive::ArchiveFile;
use octets::R;

/// Un symbole de l'objet : son nom, l'octet du fichier où ce nom commence, défini et visible des autres objets, ou
/// référencé sans être défini.
pub struct Sym {
    pub name: Vec<u8>,
    pub at: usize,
    pub global_def: bool,
    pub undef: bool,
}

/// Ce qu'un lecteur rend d'un objet : ses symboles dans l'ordre de sa table, les noms de ses sections, et ses directives
/// d'éditeur de liens (COFF).
pub struct Lu {
    pub syms: Vec<Sym>,
    pub sections: Vec<Vec<u8>>,
    pub directives: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Elf,
    MachO,
    Coff,
    Wasm,
}

struct Args {
    entree: String,
    sortie: String,
    tag: Vec<u8>,
    gardes: Vec<Vec<u8>>,
}

fn args() -> R<Args> {
    let mut a = std::env::args().skip(1);
    let (mut pos, mut tag, mut gardes) = (Vec::new(), None, Vec::new());
    while let Some(x) = a.next() {
        match x.as_str() {
            "--tag" => tag = a.next(),
            "--garde" => gardes.push(a.next().ok_or("--garde sans préfixe")?.into_bytes()),
            _ => pos.push(x),
        }
    }
    let tag = tag.ok_or("--tag manque")?.into_bytes();
    if tag.len() != 2 || !tag.iter().all(u8::is_ascii_alphanumeric) {
        return Err("--tag prend deux caractères alphanumériques".into());
    }
    if gardes.is_empty() {
        return Err("--garde manque : sans façade, il n'y aurait rien à lier".into());
    }
    let [entree, sortie] = <[String; 2]>::try_from(pos)
        .map_err(|_| "usage : isoler ENTREE SORTIE --tag Tw --garde tw_")?;
    Ok(Args {
        entree,
        sortie,
        tag,
        gardes,
    })
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("isoler : {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> R<()> {
    let a = args()?;
    let brut = std::fs::read(&a.entree).map_err(|e| format!("{} : {e}", a.entree))?;
    let (nom, mut objet) = objet_de_code(&brut)?;
    let format = match FileKind::parse(objet.as_slice()).map_err(|e| e.to_string())? {
        FileKind::Elf64 => Format::Elf,
        FileKind::MachO64 => Format::MachO,
        FileKind::Coff | FileKind::CoffBig => Format::Coff,
        FileKind::Wasm => Format::Wasm,
        k => return Err(format!("format non pris en charge : {k:?}")),
    };
    let gardes = if format == Format::Wasm {
        let r = wasm::localiser(&mut objet, &a.gardes)?;
        refuser_rust_indefini(r.indefinis.iter().map(Vec::as_slice))?;
        eprintln!(
            "{nom} : {} symboles rendus locaux, {} gardés, {} références externes",
            r.locaux,
            r.gardes.len(),
            r.indefinis.len()
        );
        r.gardes
    } else {
        renommer(format, &mut objet, &a.tag, &a.gardes)?
    };
    if gardes.is_empty() {
        return Err("aucun symbole de la façade dans l'objet".into());
    }
    let archive = ecrire_archive(format, objet, &a.sortie)?;
    verifier_index(&archive, &gardes)?;
    std::fs::write(&a.sortie, &archive).map_err(|e| format!("{} : {e}", a.sortie))
}

/// le seul membre de code de l'archive (`*.rcgu.o` hors `compiler_builtins`) ; les autres sont fournis par l'hôte
fn objet_de_code(brut: &[u8]) -> R<(String, Vec<u8>)> {
    let archive = ArchiveFile::parse(brut).map_err(|e| e.to_string())?;
    let mut code = Vec::new();
    let mut ecartes = 0;
    for m in archive.members() {
        let m = m.map_err(|e| e.to_string())?;
        let nom = String::from_utf8_lossy(m.name()).into_owned();
        if nom.contains(".rcgu.o") && !nom.contains("compiler_builtins") {
            code.push((nom, m.data(brut).map_err(|e| e.to_string())?.to_vec()));
        } else {
            ecartes += 1;
        }
    }
    if code.len() != 1 {
        return Err(format!(
            "{} objets de code au lieu d'un : compiler en fat LTO avec une unité de code",
            code.len()
        ));
    }
    eprintln!(
        "{} : {ecartes} membres de compiler_builtins écartés",
        code[0].0
    );
    Ok(code.remove(0))
}

/// un nom de symbole Rust (legacy `_ZN`, v0 `_R`), le `_` de Mach-O ôté
fn est_rust(nom: &[u8]) -> bool {
    let n = nom
        .strip_prefix(b"_")
        .filter(|n| n.starts_with(b"_"))
        .unwrap_or(nom);
    n.starts_with(b"_ZN")
        || (n.starts_with(b"_R") && n.get(2).is_some_and(|c| b"NICMXYB".contains(c)))
}

/// Une référence indéfinie à un symbole Rust se lierait à la std de l'hôte, d'une autre version : refusée.
fn refuser_rust_indefini<'a>(indefinis: impl Iterator<Item = &'a [u8]>) -> R<()> {
    let rust: Vec<String> = indefinis
        .filter(|n| est_rust(n))
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    if rust.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "références indéfinies à des symboles Rust : {}",
            rust.join(", ")
        ))
    }
}

fn lire(format: Format, d: &[u8]) -> R<Lu> {
    match format {
        Format::Elf => elf::lire(d),
        Format::MachO => macho::lire(d),
        Format::Coff => coff::lire(d),
        Format::Wasm => unreachable!("le wasm se localise, il ne se renomme pas"),
    }
}

/// un symbole de la façade C, le `_` des noms C de Mach-O ôté
fn est_garde(format: Format, nom: &[u8], gardes: &[Vec<u8>]) -> bool {
    let n = match format {
        Format::MachO => nom.strip_prefix(b"_").unwrap_or(nom),
        _ => nom,
    };
    gardes.iter().any(|g| n.starts_with(g))
}

/// Renomme sur place les symboles définis hors de la façade, relit l'objet et vérifie chaque nom ; rend les noms gardés.
fn renommer(format: Format, d: &mut [u8], tag: &[u8], gardes: &[Vec<u8>]) -> R<Vec<Vec<u8>>> {
    let avant = lire(format, d)?;
    refuser_rust_indefini(
        avant
            .syms
            .iter()
            .filter(|s| s.undef)
            .map(|s| s.name.as_slice()),
    )?;
    let mut carte: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    let mut gardes_vus = Vec::new();
    for s in avant.syms.iter().filter(|s| s.global_def) {
        if est_garde(format, &s.name, gardes) {
            gardes_vus.push(s.name.clone());
            continue;
        }
        if s.name.len() < 3 {
            return Err(format!(
                "nom trop court pour être renommé : {:?}",
                String::from_utf8_lossy(&s.name)
            ));
        }
        let mut neuf = tag.to_vec();
        neuf.extend_from_slice(&s.name[2..]);
        carte.insert(s.name.clone(), neuf);
    }
    let existants: HashSet<&[u8]> = avant.syms.iter().map(|s| s.name.as_slice()).collect();
    let neufs: HashSet<&[u8]> = carte.values().map(Vec::as_slice).collect();
    if neufs.len() != carte.len() {
        return Err("deux symboles prendraient le même nom".into());
    }
    if let Some(n) = neufs.iter().find(|n| existants.contains(*n)) {
        return Err(format!("le nom {} existe déjà", String::from_utf8_lossy(n)));
    }
    if let Some(n) = carte.keys().find(|n| contient(&avant.directives, n)) {
        return Err(format!("une directive cite {}", String::from_utf8_lossy(n)));
    }
    for s in avant.syms.iter().filter(|s| carte.contains_key(&s.name)) {
        d[s.at..s.at + 2].copy_from_slice(tag);
    }
    let apres = lire(format, d)?;
    if apres.syms.len() != avant.syms.len() || apres.sections.len() != avant.sections.len() {
        return Err("la relecture ne retrouve pas les mêmes tables".into());
    }
    for (a, b) in avant.syms.iter().zip(&apres.syms) {
        let attendu = carte.get(&a.name).unwrap_or(&a.name);
        if &b.name != attendu {
            return Err(format!(
                "{} devient {} au lieu de {} : un nom partagé dans la table des chaînes",
                String::from_utf8_lossy(&a.name),
                String::from_utf8_lossy(&b.name),
                String::from_utf8_lossy(attendu)
            ));
        }
    }
    let mut sections_touchees = 0;
    for (a, b) in avant.sections.iter().zip(&apres.sections) {
        if a != b {
            if !section_sure(a, b) {
                return Err(format!(
                    "la section {} deviendrait {}",
                    String::from_utf8_lossy(a),
                    String::from_utf8_lossy(b)
                ));
            }
            sections_touchees += 1;
        }
    }
    eprintln!(
        "{} symboles renommés ({}..), {} gardés, {} références externes, {} noms de section suffixés touchés",
        carte.len(),
        String::from_utf8_lossy(tag),
        gardes_vus.len(),
        avant.syms.iter().filter(|s| s.undef).count(),
        sections_touchees
    );
    if std::env::var_os("ISOLER_DETAIL").is_some() {
        let mut noms: Vec<_> = carte.keys().map(|n| String::from_utf8_lossy(n)).collect();
        noms.sort();
        eprintln!("  renommés : {}", noms.join(" "));
        let mut ext: Vec<_> = avant
            .syms
            .iter()
            .filter(|s| s.undef)
            .map(|s| String::from_utf8_lossy(&s.name))
            .collect();
        ext.sort();
        eprintln!("  externes : {}", ext.join(" "));
    }
    Ok(gardes_vus)
}

/// Un nom de section qui partage sa fin avec un symbole renommé (`.text._ZN...`, `.rela.text._ZN...`) change après son
/// premier composant : sa famille, celle que lit l'éditeur de liens, ne change pas.
fn section_sure(avant: &[u8], apres: &[u8]) -> bool {
    let commun = avant.iter().zip(apres).take_while(|(x, y)| x == y).count();
    let famille = avant
        .iter()
        .skip(1)
        .position(|&c| c == b'.' || c == b'$')
        .map(|i| i + 2);
    avant.len() == apres.len() && famille.is_some_and(|f| commun >= f)
}

fn contient(foin: &[u8], aiguille: &[u8]) -> bool {
    !aiguille.is_empty() && foin.windows(aiguille.len()).any(|w| w == aiguille)
}

fn ecrire_archive(format: Format, objet: Vec<u8>, sortie: &str) -> R<Vec<u8>> {
    let kind = match format {
        Format::Elf | Format::Wasm => ArchiveKind::Gnu,
        Format::MachO => ArchiveKind::Darwin,
        Format::Coff => ArchiveKind::Coff,
    };
    let stem = std::path::Path::new(sortie)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.strip_prefix("lib").unwrap_or(s))
        .ok_or("nom de sortie illisible")?;
    let membres = [NewArchiveMember::new(
        objet,
        &DEFAULT_OBJECT_READER,
        format!("{stem}.o"),
    )];
    let mut w = Cursor::new(Vec::new());
    write_archive_to_stream(&mut w, &membres, kind, false, None).map_err(|e| e.to_string())?;
    Ok(w.into_inner())
}

/// l'index de l'archive écrite cite chaque symbole de la façade : sans lui, l'éditeur de liens ne trouverait rien
fn verifier_index(archive: &[u8], gardes: &[Vec<u8>]) -> R<()> {
    let a = ArchiveFile::parse(archive).map_err(|e| e.to_string())?;
    let index: HashSet<Vec<u8>> = a
        .symbols()
        .map_err(|e| e.to_string())?
        .ok_or("archive sans index")?
        .map(|s| s.map(|s| s.name().to_vec()))
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let manquants: Vec<String> = gardes
        .iter()
        .filter(|g| !index.contains(*g))
        .map(|g| String::from_utf8_lossy(g).into_owned())
        .collect();
    if !manquants.is_empty() {
        return Err(format!(
            "absents de l'index de l'archive : {}",
            manquants.join(", ")
        ));
    }
    eprintln!("index : {} symboles, la façade entière", index.len());
    Ok(())
}
