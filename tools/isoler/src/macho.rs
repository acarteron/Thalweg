//! Mach-O 64 bits, petit-boutiste (x86_64-apple-darwin, aarch64-apple-darwin).

use crate::octets::{R, cstr, fixe, u8_, u32_, u64_};
use crate::{Lu, Sym};

const MH_MAGIC_64: usize = 0xfeed_facf;
const LC_SYMTAB: usize = 0x2;
const LC_SEGMENT_64: usize = 0x19;
const N_STAB: u8 = 0xe0;
const N_PEXT: u8 = 0x10;
const N_TYPE: u8 = 0x0e;
const N_EXT: u8 = 0x01;
const N_UNDF: u8 = 0x0;

pub fn lire(d: &[u8]) -> R<Lu> {
    if u32_(d, 0)? != MH_MAGIC_64 {
        return Err("Mach-O 64 bits attendu".into());
    }
    let ncmds = u32_(d, 16)?;
    let mut at = 32;
    let mut sections = Vec::new();
    let mut symtab = None;
    for _ in 0..ncmds {
        let (cmd, taille) = (u32_(d, at)?, u32_(d, at + 4)?);
        if cmd == LC_SYMTAB {
            symtab = Some((u32_(d, at + 8)?, u32_(d, at + 12)?, u32_(d, at + 16)?));
        } else if cmd == LC_SEGMENT_64 {
            for s in 0..u32_(d, at + 64)? {
                let sec = at + 72 + s * 80;
                let mut nom = fixe(d, sec + 16, 16)?;
                nom.push(b',');
                nom.extend(fixe(d, sec, 16)?);
                sections.push(nom);
            }
        }
        if taille == 0 {
            return Err("commande de chargement de taille nulle".into());
        }
        at += taille;
    }
    let (symoff, nsyms, stroff) = symtab.ok_or("pas de LC_SYMTAB")?;
    let mut syms = Vec::with_capacity(nsyms);
    for i in 0..nsyms {
        let e = symoff + i * 16;
        let at = stroff + u32_(d, e)?;
        let ty = u8_(d, e + 4)?;
        let externe = ty & N_STAB == 0 && ty & (N_EXT | N_PEXT) != 0;
        // un N_UNDF de valeur non nulle est un symbole commun : il est défini
        let indefini = ty & N_TYPE == N_UNDF && u64_(d, e + 8)? == 0;
        syms.push(Sym {
            name: cstr(d, at)?,
            at,
            global_def: externe && !indefini,
            undef: externe && indefini,
        });
    }
    Ok(Lu {
        syms,
        sections,
        directives: Vec::new(),
    })
}
