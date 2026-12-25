//! This device's keys and the devices it has been paired with, in one private file.
use crate::{proto::Extra, secure::Intro};
use anyhow::{Context, Result};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::{Path, PathBuf}};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    /// SHA-384 of the peer's ML-DSA-87 public key, hex. This is what is actually trusted.
    pub key: String,
    /// Where to reach the peer (iroh endpoint id). Only stored by viewers.
    pub address: String,
    pub name: String,
    /// Viewers: it does not know this one yet, but somebody it knows vouches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<Intro>,
}

/// Requests are accepted without asking, until the device was restarted twice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoAccept {
    /// Which start of the system it was last seen in.
    boot: String,
    /// Restarts it still survives.
    restarts: u8,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
struct Data {
    /// iroh routing key, 32 bytes hex. Only used for addressing.
    route_key: String,
    /// ML-DSA-87 private key, PKCS#8 hex.
    identity_key: String,
    devices: Vec<Device>,
    /// Hosts: keys that were removed. Somebody else's word does not bring them back.
    #[serde(default)]
    removed: Vec<String>,
    allow_control: bool,
    /// Hosts: what else may be asked for.
    #[serde(default)]
    extras: Vec<Extra>,
    /// Hosts: open the app when the computer or phone starts.
    #[serde(default = "yes")]
    autostart: bool,
    /// Hosts: send sound along with the picture.
    #[serde(default = "yes")]
    sound: bool,
    #[serde(default)]
    auto_accept: Option<AutoAccept>,
    /// Viewers: move sessions through Cloudflare.
    #[serde(default)]
    cloudflare: bool,
    /// Viewers: shown to others instead of the computer's name. Empty: not set.
    #[serde(default)]
    alias: String,
}

pub struct Store {
    path: PathBuf,
    data: Data,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join("device.json");
        if path.exists() {
            // Never silently replace a damaged file: that would discard the identity.
            let data = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("{} is damaged", path.display()))?;
            return Ok(Self { path, data });
        }
        let mut route = [0u8; 32];
        aws_lc_rs::rand::fill(&mut route)?;
        let s = Self {
            path,
            data: Data {
                route_key: HEXLOWER.encode(&route),
                identity_key: HEXLOWER.encode(&crate::secure::generate_identity()?),
                devices: vec![],
                removed: vec![],
                allow_control: true,
                extras: vec![],
                autostart: true,
                sound: true,
                auto_accept: None,
                cloudflare: false,
                alias: String::new(),
            },
        };
        s.save()?;
        Ok(s)
    }

    fn save(&self) -> Result<()> {
        let tmp = self.path.with_extension("tmp");
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(&self.data)?)?;
        f.sync_all()?;
        fs::rename(tmp, &self.path)?;
        Ok(())
    }

    pub fn route_key(&self) -> Result<[u8; 32]> {
        HEXLOWER.decode(self.data.route_key.as_bytes())?.try_into().ok().context("bad route key")
    }
    pub fn identity_key(&self) -> Result<Vec<u8>> {
        Ok(HEXLOWER.decode(self.data.identity_key.as_bytes())?)
    }
    pub fn devices(&self) -> &[Device] {
        &self.data.devices
    }
    pub fn find(&self, key: &str) -> Option<&Device> {
        self.data.devices.iter().find(|d| d.key == key)
    }
    pub fn add(&mut self, d: Device) -> Result<()> {
        self.data.devices.retain(|x| x.key != d.key);
        self.data.removed.retain(|x| *x != d.key);
        self.data.devices.push(d);
        self.save()
    }
    pub fn remove(&mut self, key: &str) -> Result<()> {
        self.data.devices.retain(|x| x.key != key);
        if !self.removed(key) {
            self.data.removed.push(key.into());
        }
        self.save()
    }
    pub fn removed(&self, key: &str) -> bool {
        self.data.removed.iter().any(|x| x == key)
    }
    /// That device knows this one by now.
    pub fn introduced(&mut self, key: &str) -> Result<()> {
        let Some(d) = self.data.devices.iter_mut().find(|d| d.key == key && d.intro.is_some()) else { return Ok(()) };
        d.intro = None;
        self.save()
    }
    pub fn sound(&self) -> bool {
        self.data.sound
    }
    pub fn set_sound(&mut self, on: bool) -> Result<()> {
        self.data.sound = on;
        self.save()
    }
    /// How many restarts accepting automatically still survives; None: it is off.
    pub fn auto_accept(&self) -> Option<u8> {
        self.data.auto_accept.as_ref().map(|a| a.restarts)
    }
    /// `boot` differs after every restart of the system. Survives one of them.
    pub fn set_auto_accept(&mut self, boot: Option<&str>) -> Result<()> {
        self.data.auto_accept = boot.map(|b| AutoAccept { boot: b.into(), restarts: 1 });
        self.save()
    }
    /// Has to be called at every start of the app: counts restarts and switches it off after the second.
    pub fn count_restart(&mut self, boot: &str) -> Result<()> {
        let Some(a) = &self.data.auto_accept else { return Ok(()) };
        if a.boot == boot && !boot.is_empty() {
            return Ok(());
        }
        let left = a.restarts.checked_sub(1).filter(|_| !boot.is_empty());
        self.data.auto_accept = left.map(|restarts| AutoAccept { boot: boot.into(), restarts });
        let saved = self.save();
        if saved.is_err() {
            // It could not be counted, so it must not go on.
            self.data.auto_accept = None;
        }
        saved
    }
    pub fn alias(&self) -> &str {
        &self.data.alias
    }
    pub fn set_alias(&mut self, name: String) -> Result<()> {
        self.data.alias = name;
        self.save()
    }
    pub fn cloudflare(&self) -> bool {
        self.data.cloudflare
    }
    pub fn set_cloudflare(&mut self, on: bool) -> Result<()> {
        self.data.cloudflare = on;
        self.save()
    }
    pub fn autostart(&self) -> bool {
        self.data.autostart
    }
    pub fn set_autostart(&mut self, on: bool) -> Result<()> {
        self.data.autostart = on;
        self.save()
    }
    pub fn extras(&self) -> &[Extra] {
        &self.data.extras
    }
    pub fn set_extra(&mut self, x: Extra, on: bool) -> Result<()> {
        self.data.extras.retain(|e| *e != x);
        if on {
            self.data.extras.push(x);
        }
        self.save()
    }
    pub fn allow_control(&self) -> bool {
        self.data.allow_control
    }
    pub fn set_allow_control(&mut self, on: bool) -> Result<()> {
        self.data.allow_control = on;
        self.save()
    }
}
