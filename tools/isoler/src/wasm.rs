//! wasm relogeable (wasm32-unknown-unknown) : les symboles définis hors de la façade C deviennent locaux, sur place.
//!
//! Le wasm n'impose pas d'ordre aux symboles locaux : le drapeau de liaison de chaque symbole de la sous-section
//! WASM_SYMBOL_TABLE de la section « linking » se réécrit à la même longueur LEB128, sans rien déplacer.

use crate::octets::{R, u8_};

const SOUS_SECTION_SYMBOLES: u8 = 8;
const UNDEFINED: u32 = 0x10;
const EXPLICIT_NAME: u32 = 0x40;
const BINDING_MASK: u32 = 0x3;
const BINDING_LOCAL: u32 = 0x2;

pub struct Rapport {
    pub locaux: usize,
    pub gardes: Vec<Vec<u8>>,
    pub indefinis: Vec<Vec<u8>>,
}

/// un LEB128 non signé : sa valeur, son début et sa longueur
fn leb(b: &[u8], p: &mut usize) -> R<(u32, usize, usize)> {
    let debut = *p;
    let (mut v, mut decalage) = (0u32, 0);
    loop {
        let x = *b.get(*p).ok_or("LEB128 hors du fichier")?;
        *p += 1;
        if decalage >= 32 {
            return Err("LEB128 trop long".into());
        }
        v |= u32::from(x & 0x7f) << decalage;
        decalage += 7;
        if x & 0x80 == 0 {
            return Ok((v, debut, *p - debut));
        }
    }
}

fn ecrire_leb(b: &mut [u8], at: usize, n: usize, mut v: u32) -> R<()> {
    for i in 0..n {
        let mut octet = (v & 0x7f) as u8;
        v >>= 7;
        if i + 1 < n {
            octet |= 0x80;
        }
        b[at + i] = octet;
    }
    if v == 0 {
        Ok(())
    } else {
        Err("le drapeau ne tient plus dans sa longueur".into())
    }
}

fn nom(b: &[u8], p: &mut usize) -> R<Vec<u8>> {
    let (n, _, _) = leb(b, p)?;
    let fin = *p + n as usize;
    let s = b.get(*p..fin).ok_or("nom hors du fichier")?.to_vec();
    *p = fin;
    Ok(s)
}

pub fn localiser(b: &mut [u8], gardes: &[Vec<u8>]) -> R<Rapport> {
    if b.get(0..4) != Some(b"\0asm".as_slice()) {
        return Err("module wasm attendu".into());
    }
    let mut r = Rapport {
        locaux: 0,
        gardes: Vec::new(),
        indefinis: Vec::new(),
    };
    let mut table_vue = false;
    let mut p = 8;
    while p < b.len() {
        let id = u8_(b, p)?;
        p += 1;
        let (taille, _, _) = leb(b, &mut p)?;
        let fin = p + taille as usize;
        if fin > b.len() {
            return Err("section hors du fichier".into());
        }
        if id == 0 {
            let mut q = p;
            if nom(b, &mut q)? == b"linking" {
                leb(b, &mut q)?; // version
                while q < fin {
                    let ty = u8_(b, q)?;
                    q += 1;
                    let (staille, _, _) = leb(b, &mut q)?;
                    let sfin = q + staille as usize;
                    if ty == SOUS_SECTION_SYMBOLES {
                        table_vue = true;
                        symboles(b, q, gardes, &mut r)?;
                    }
                    q = sfin;
                }
            }
        }
        p = fin;
    }
    if !table_vue {
        return Err("pas de table des symboles (section linking)".into());
    }
    Ok(r)
}

fn symboles(b: &mut [u8], mut r: usize, gardes: &[Vec<u8>], rap: &mut Rapport) -> R<()> {
    let (nombre, _, _) = leb(b, &mut r)?;
    for _ in 0..nombre {
        let genre = u8_(b, r)?;
        r += 1;
        let (drapeaux, at, n) = leb(b, &mut r)?;
        let indefini = drapeaux & UNDEFINED != 0;
        let mut s = None;
        match genre {
            // fonction, global, événement, table : un index, puis un nom s'il est défini ou explicite
            0 | 2 | 4 | 5 => {
                leb(b, &mut r)?;
                if !indefini || drapeaux & EXPLICIT_NAME != 0 {
                    s = Some(nom(b, &mut r)?);
                }
            }
            // donnée : un nom, puis segment, décalage et taille si elle est définie
            1 => {
                s = Some(nom(b, &mut r)?);
                if !indefini {
                    for _ in 0..3 {
                        leb(b, &mut r)?;
                    }
                }
            }
            // section : un index, jamais de nom
            3 => {
                leb(b, &mut r)?;
            }
            g => return Err(format!("symbole wasm de genre inconnu {g}")),
        }
        let Some(s) = s else { continue };
        if indefini {
            rap.indefinis.push(s);
        } else if gardes.iter().any(|g| s.starts_with(g)) {
            if drapeaux & BINDING_MASK == BINDING_LOCAL {
                return Err(format!("{} est local", String::from_utf8_lossy(&s)));
            }
            rap.gardes.push(s);
        } else if drapeaux & BINDING_MASK != BINDING_LOCAL {
            ecrire_leb(b, at, n, (drapeaux & !BINDING_MASK) | BINDING_LOCAL)?;
            rap.locaux += 1;
        }
    }
    Ok(())
}
