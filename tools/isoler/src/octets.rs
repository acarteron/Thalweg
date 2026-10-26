//! Lectures bornées dans un fichier objet : un décalage hors du fichier est une erreur, jamais une panique.

pub type R<T> = Result<T, String>;

pub fn tranche(d: &[u8], at: usize, n: usize) -> R<&[u8]> {
    at.checked_add(n)
        .and_then(|fin| d.get(at..fin))
        .ok_or_else(|| format!("lecture hors du fichier ({n} octets en {at:#x})"))
}

pub fn u8_(d: &[u8], at: usize) -> R<u8> {
    Ok(tranche(d, at, 1)?[0])
}

pub fn u16_(d: &[u8], at: usize) -> R<usize> {
    let b = tranche(d, at, 2)?;
    Ok(usize::from(u16::from_le_bytes([b[0], b[1]])))
}

pub fn u32_(d: &[u8], at: usize) -> R<usize> {
    let b = tranche(d, at, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

pub fn u64_(d: &[u8], at: usize) -> R<usize> {
    let b: [u8; 8] = tranche(d, at, 8)?.try_into().expect("huit octets");
    usize::try_from(u64::from_le_bytes(b)).map_err(|_| format!("décalage trop grand en {at:#x}"))
}

/// la chaîne terminée par NUL qui commence en `at`
pub fn cstr(d: &[u8], at: usize) -> R<Vec<u8>> {
    let reste = d
        .get(at..)
        .ok_or_else(|| format!("chaîne hors du fichier en {at:#x}"))?;
    let fin = reste
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| format!("chaîne sans NUL en {at:#x}"))?;
    Ok(reste[..fin].to_vec())
}

/// un nom de longueur fixe (COFF, Mach-O), complété de NUL
pub fn fixe(d: &[u8], at: usize, n: usize) -> R<Vec<u8>> {
    let b = tranche(d, at, n)?;
    let fin = b.iter().position(|&x| x == 0).unwrap_or(n);
    Ok(b[..fin].to_vec())
}
