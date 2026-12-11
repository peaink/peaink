//! The freedesktop Secret Service over the session bus (GNOME Keyring, KeePassXC and others),
//! blocking: "The Secret Service API allows client applications to store secrets securely in a
//! service running in the user's login session." (specification). Each item is found by two
//! attributes (`application` = `com.vanjobber.dictation` or, read only, `com.vanjobber.vanspeak`; `item` = `auth`
//! or `pending`) in the default collection, and transferred in a "plain" session: the bytes cross only the user's
//! own session bus, as `secret-tool` sends them.
//!
//! Never prompts: a locked collection or item counts as unavailable (an error), so the
//! resident never puts a keyring dialog in front of the person; [`crate::KeyringStore`] then
//! keeps the sign-in in the 0600 file and logs it. Untested against a real keyring on this
//! Mac; it is type-checked for Linux, and its first run is on the device it is for.
//!
//! The bus client is [`crate::dbus`] (zbus 6's message encoding, our own blocking socket; 2026-12-02).

use crate::dbus::Conn;
use dictation_core::chatgpt::store::{Item, SecretStore, StoreError};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use zbus::wire::DynamicDeserialize;
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const BUS: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
/// The `application` attribute written (brand.toml [identity] rdns).
pub const APPLICATIONS: [&str; 1] = [dictation_core::brand::identity::RDNS];
/// Read too, never written: the first name the rename gave this item (builds of rename PRs 1 to 5
/// wrote it beside Inkwire's), so no sign-in made then is lost. Removed with the others.
pub const EARLIER_APPLICATION: &str = "com.vanjobber.vanspeak";
/// Every application read, newest first.
const READ: [&str; 2] = [APPLICATIONS[0], EARLIER_APPLICATION];

/// (session, parameters, value, content type): the specification's `Secret` struct.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

pub struct SecretService {
    conn: Mutex<Conn>,
    session: OwnedObjectPath,
    collection: OwnedObjectPath,
}

fn item_name(item: Item) -> &'static str {
    match item {
        Item::Auth => "auth",
        Item::PendingSignIn => "pending",
    }
}

fn attributes(app: &'static str, item: Item) -> HashMap<&'static str, &'static str> {
    HashMap::from([("application", app), ("item", item_name(item))])
}

fn no_prompt(prompt: &ObjectPath) -> bool {
    prompt.as_str() == "/"
}

/// Call `member` on the Secret Service object at `path` and decode its reply.
fn call<B, R>(conn: &mut Conn, path: &str, iface: &str, member: &str, body: &B) -> Result<R, String>
where
    B: serde::Serialize + DynamicType,
    R: for<'d> DynamicDeserialize<'d>,
{
    let m = conn.call(BUS, path, iface, member, body)?;
    m.body().deserialize::<R>().map_err(|e| format!("{iface}.{member}: {e}"))
}

impl SecretService {
    /// Connect, open a plain session and find the default collection, unlocked. Err when any
    /// of it is missing: no session bus, no Secret Service, no default collection, or locked.
    pub fn connect() -> Result<Self, String> {
        let mut conn = Conn::session().map_err(|e| format!("no session bus: {e}"))?;
        let (_, session): (OwnedVariant, OwnedObjectPath) = call(&mut conn, SERVICE_PATH, SERVICE, "OpenSession", &("plain", Variant::from(""))).map_err(|e| format!("no Secret Service: {e}"))?;
        let collection: OwnedObjectPath = call(&mut conn, SERVICE_PATH, SERVICE, "ReadAlias", &("default",))?;
        if collection.as_str() == "/" {
            return Err("the Secret Service has no default collection".into());
        }
        let locked: OwnedVariant = call(&mut conn, collection.as_str(), "org.freedesktop.DBus.Properties", "Get", &(COLLECTION, "Locked"))?;
        if bool::try_from(locked).map_err(|e| format!("the collection's Locked: {e}"))? {
            return Err("the default keyring is locked".into());
        }
        Ok(SecretService { conn: Mutex::new(conn), session, collection })
    }

    fn conn(&self) -> MutexGuard<'_, Conn> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The unlocked items carrying this item's attributes under `app` (normally one).
    fn find(&self, app: &'static str, item: Item) -> Result<Vec<OwnedObjectPath>, String> {
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&mut self.conn(), SERVICE_PATH, SERVICE, "SearchItems", &(attributes(app, item),))?;
        if unlocked.is_empty() && !locked.is_empty() {
            return Err("the item is locked".into());
        }
        Ok(unlocked)
    }
}

impl SecretService {
    fn write_one(&self, app: &'static str, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        // Each item under the product's name, as a keyring manager (Seahorse) lists it.
        let product = dictation_core::brand::DISPLAY_NAME;
        let label = match item {
            Item::Auth => format!("{product} ChatGPT sign-in"),
            Item::PendingSignIn => format!("{product} ChatGPT sign-in (pending device code)"),
        };
        let properties: HashMap<&str, Variant> = HashMap::from([("org.freedesktop.Secret.Item.Label", Variant::from(label.as_str())), ("org.freedesktop.Secret.Item.Attributes", Variant::from(attributes(app, item)))]);
        let secret = (&self.session, Vec::<u8>::new(), bytes.to_vec(), "application/json");
        // replace = true: an item with the same attributes is overwritten in one step.
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&mut self.conn(), self.collection.as_str(), COLLECTION, "CreateItem", &(properties, secret, true)).map_err(StoreError::Write)?;
        if !no_prompt(&prompt) {
            return Err(StoreError::Write("the keyring asked for a prompt (locked)".into()));
        }
        Ok(())
    }
}

impl SecretStore for SecretService {
    /// Every copy is read; the latest refreshed one is current (an old build after a rollback
    /// writes only Inkwire's, which would leave the new one stale).
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        let mut copies = Vec::new();
        for app in READ {
            let found = self.find(app, item).map_err(StoreError::Read)?;
            let Some(path) = found.first() else { continue };
            let (_, _, value, _): Secret = call(&mut self.conn(), path.as_str(), ITEM, "GetSecret", &(&self.session,)).map_err(StoreError::Read)?;
            copies.push(value);
        }
        Ok(copies.into_iter().reduce(dictation_core::chatgpt::store::current_copy))
    }

    /// Both items, Inkwire's first: should the second fail, the old build's copy is current and
    /// the error is returned, so the store's caller keeps the sign-in in the file as before.
    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        for app in APPLICATIONS.iter().rev() {
            self.write_one(app, item, bytes)?;
        }
        Ok(())
    }

    fn remove(&self, item: Item) -> Result<(), StoreError> {
        for app in READ {
            for path in self.find(app, item).map_err(StoreError::Write)? {
                let prompt: OwnedObjectPath = call(&mut self.conn(), path.as_str(), ITEM, "Delete", &()).map_err(StoreError::Write)?;
                if !no_prompt(&prompt) {
                    return Err(StoreError::Write("the keyring asked for a prompt (locked)".into()));
                }
            }
        }
        Ok(())
    }

    /// The keyring has no cross-process lock of its own; KeyringStore holds the file lock.
    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
        f();
        Ok(())
    }

    fn location(&self, item: Item) -> String {
        format!("the Secret Service (application={}, item={}; {} read too)", APPLICATIONS[0], item_name(item), EARLIER_APPLICATION)
    }
}
