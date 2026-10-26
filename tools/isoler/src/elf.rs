//! ELF 64 bits, petit-boutiste (x86_64-unknown-linux-gnu).

use crate::octets::{R, cstr, u8_, u16_, u32_, u64_};
use crate::{Lu, Sym};

const SHT_SYMTAB: usize = 2;
const SHN_UNDEF: usize = 0;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const STB_GNU_UNIQUE: u8 = 10;

pub fn lire(d: &[u8]) -> R<Lu> {
    if d.get(0..6) != Some(b"\x7fELF\x02\x01".as_slice()) {
        return Err("ELF attendu en 64 bits petit-boutiste".into());
    }
    let shoff = u64_(d, 0x28)?;
    let mut shnum = u16_(d, 0x3c)?;
    let mut shstrndx = u16_(d, 0x3e)?;
    let sh = |i: usize| shoff + i * 64;
    // plus de 0xff00 sections : leur nombre et l'index des noms passent dans la section 0
    if shnum == 0 {
        shnum = u64_(d, sh(0) + 0x20)?;
    }
    if shstrndx == 0xffff {
        shstrndx = u32_(d, sh(0) + 0x28)?;
    }
    let noms = u64_(d, sh(shstrndx) + 0x18)?;
    let mut sections = Vec::with_capacity(shnum);
    let mut symtab = None;
    for i in 0..shnum {
        sections.push(cstr(d, noms + u32_(d, sh(i))?)?);
        if u32_(d, sh(i) + 4)? == SHT_SYMTAB {
            symtab = Some(i);
        }
    }
    let symtab = symtab.ok_or("pas de table des symboles")?;
    let (off, taille) = (u64_(d, sh(symtab) + 0x18)?, u64_(d, sh(symtab) + 0x20)?);
    let chaines = u64_(d, sh(u32_(d, sh(symtab) + 0x28)?) + 0x18)?;
    let mut syms = Vec::new();
    // le symbole 0 est l'entrée nulle
    for e in (off..off + taille).step_by(24).skip(1) {
        let at = chaines + u32_(d, e)?;
        let lien = u8_(d, e + 4)? >> 4;
        let shndx = u16_(d, e + 6)?;
        let global = matches!(lien, STB_GLOBAL | STB_WEAK | STB_GNU_UNIQUE);
        syms.push(Sym {
            name: cstr(d, at)?,
            at,
            global_def: global && shndx != SHN_UNDEF,
            undef: global && shndx == SHN_UNDEF,
        });
    }
    Ok(Lu {
        syms,
        sections,
        directives: Vec::new(),
    })
}
