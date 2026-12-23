//! Used by release.sh.
//! `release keygen KEY PUBLIC` makes the signing key; `release sign KEY VERSION NOTES DIR FILE...`
//! writes DIR/update.json and DIR/update.sig.
use anyhow::{Context, Result, bail};
use aws_lc_rs::{digest, signature::{KeyPair, ML_DSA_87_SIGNING, PqdsaKeyPair}};
use std::{fs, io::Write, path::Path};
use twin_core::update::{File, List, check, sign};

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen", key, public] => {
            let k = twin_core::secure::generate_identity()?;
            let mut o = fs::OpenOptions::new();
            o.write(true).create_new(true); // never overwrites a key
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            let mut f = o.open(key).context(key.to_string())?;
            f.write_all(&k)?;
            f.sync_all()?;
            fs::write(public, public_key(&k)?)?;
        }
        ["sign", key, version, notes, dir, ref files @ ..] => {
            let k = fs::read(key).context("no signing key")?;
            let dir = Path::new(dir);
            let files = files.iter().map(|n| {
                let d = fs::read(dir.join(n)).with_context(|| n.to_string())?;
                let sha384 = digest::digest(&digest::SHA384, &d).as_ref().iter().map(|b| format!("{b:02x}")).collect();
                Ok((n.to_string(), File { size: d.len() as u64, sha384 }))
            }).collect::<Result<_>>()?;
            let l = serde_json::to_vec_pretty(&List { version: version.into(), notes: notes.into(), files })?;
            let s = sign(&k, &l)?;
            let built_in = fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/update.pub"))?;
            if check(&built_in, &l, &s, "0.0.0")?.is_none() {
                bail!("bad version");
            }
            fs::write(dir.join("update.json"), l)?;
            fs::write(dir.join("update.sig"), s)?;
        }
        _ => bail!("see the comment at the top of this file"),
    }
    Ok(())
}

fn public_key(pkcs8: &[u8]) -> Result<Vec<u8>> {
    let k = PqdsaKeyPair::from_pkcs8(&ML_DSA_87_SIGNING, pkcs8).context("bad key")?;
    Ok(k.public_key().as_ref().to_vec())
}
