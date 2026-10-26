//! COFF x86_64 (x86_64-pc-windows-msvc), en-tête classique ou « bigobj ».

use crate::octets::{R, cstr, fixe, tranche, u8_, u16_, u32_};
use crate::{Lu, Sym};

const CLASS_EXTERNAL: u8 = 2;
const CLASS_WEAK_EXTERNAL: u8 = 105;
const BIGOBJ_CLASSID: [u8; 16] = [
    0xc7, 0xa1, 0xba, 0xd1, 0xee, 0xba, 0xa9, 0x4b, 0xaf, 0x20, 0xfa, 0xf6, 0x6a, 0xa4, 0xdc, 0xb8,
];

/// la disposition d'un fichier COFF : où sont les sections et les symboles, et leur taille
struct Forme {
    nsections: usize,
    sections: usize,
    symboles: usize,
    nsymboles: usize,
    /// 18 octets en COFF classique, 20 en bigobj (numéro de section sur 32 bits)
    taille_sym: usize,
}

fn forme(d: &[u8]) -> R<Forme> {
    if u16_(d, 0)? == 0 && u16_(d, 2)? == 0xffff && tranche(d, 12, 16)? == BIGOBJ_CLASSID {
        return Ok(Forme {
            nsections: u32_(d, 44)?,
            sections: 56,
            symboles: u32_(d, 48)?,
            nsymboles: u32_(d, 52)?,
            taille_sym: 20,
        });
    }
    if u16_(d, 0)? != 0x8664 {
        return Err("COFF x86_64 attendu".into());
    }
    Ok(Forme {
        nsections: u16_(d, 2)?,
        sections: 20 + u16_(d, 16)?,
        symboles: u32_(d, 8)?,
        nsymboles: u32_(d, 12)?,
        taille_sym: 18,
    })
}

pub fn lire(d: &[u8]) -> R<Lu> {
    let f = forme(d)?;
    let chaines = f.symboles + f.nsymboles * f.taille_sym;
    let mut sections = Vec::with_capacity(f.nsections);
    let mut directives = Vec::new();
    for i in 0..f.nsections {
        let h = f.sections + i * 40;
        let brut = fixe(d, h, 8)?;
        let nom = match brut.strip_prefix(b"/") {
            // « /123 » : le nom est dans la table des chaînes ; « //base64 » n'apparaît que passé 10 Mo de chaînes
            Some(n) if !n.starts_with(b"/") => {
                let off: usize = std::str::from_utf8(n)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or("nom de section illisible")?;
                cstr(d, chaines + off)?
            }
            Some(_) => return Err("nom de section en base64 non pris en charge".into()),
            None => brut,
        };
        if nom == b".drectve" {
            directives.extend_from_slice(tranche(d, u32_(d, h + 20)?, u32_(d, h + 16)?)?);
        }
        sections.push(nom);
    }
    let mut syms = Vec::with_capacity(f.nsymboles);
    let mut i = 0;
    while i < f.nsymboles {
        let e = f.symboles + i * f.taille_sym;
        let (at, name) = if u32_(d, e)? == 0 {
            let at = chaines + u32_(d, e + 4)?;
            (at, cstr(d, at)?)
        } else {
            (e, fixe(d, e, 8)?)
        };
        let section = if f.taille_sym == 20 {
            u32_(d, e + 12)? as i32
        } else {
            i32::from(u16_(d, e + 12)? as u16 as i16)
        };
        let classe = u8_(d, e + f.taille_sym - 2)?;
        let aux = usize::from(u8_(d, e + f.taille_sym - 1)?);
        let valeur = u32_(d, e + 8)?;
        let externe = classe == CLASS_EXTERNAL;
        // un externe sans section mais de valeur non nulle est un symbole commun : il est défini
        let indefini = externe && section == 0 && valeur == 0;
        syms.push(Sym {
            name,
            at,
            global_def: (externe && !indefini) || classe == CLASS_WEAK_EXTERNAL,
            undef: indefini,
        });
        i += 1 + aux;
    }
    Ok(Lu {
        syms,
        sections,
        directives,
    })
}
