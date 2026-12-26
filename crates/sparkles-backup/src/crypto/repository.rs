use super::{
    data,
    objects::{EpochKeys, Scheme},
    primitive,
    recipients::{Recipient, RecoveryIdentity},
    slots::{self, Descriptor, EncryptionOptions, MAX_SLOT_BYTES, MAX_SLOTS, Slot},
};
use crate::{
    BackupError, Code, OpenEnv, RepoConfig, Result,
    layout::{self, Marker},
    repo::{is_already_exists, is_not_found},
};
use futures::{StreamExt, TryStreamExt};
use object_store::{
    ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path as Key,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

pub(super) const INIT: &str = "sparkles-repo-init.json";
const MAX_INIT_BYTES: u64 = 1 << 20;

fn parse_marker(bytes: &[u8]) -> Result<Marker> {
    Marker::parse(bytes).map_err(|_| slots::incompatible())
}

pub(crate) struct Snapshot {
    pub descriptor: Descriptor,
    pub keys: BTreeMap<u32, Arc<EpochKeys>>,
    /// The active epoch's recipients in a write-only repository, from slots that are
    /// authenticated and match the descriptor's list. `None` means that they do not match
    /// it, so nothing may be sealed.
    recipients: Option<Vec<Recipient>>,
    /// The identities that open data keys in a write-only repository.
    identities: Vec<RecoveryIdentity>,
    opened: data::Opened,
}
impl Snapshot {
    pub fn write_only(&self) -> bool {
        self.descriptor.write_only
    }
    /// The recipients that a writer wraps data keys to.
    pub fn recipients(&self) -> Result<&[Recipient]> {
        self.recipients
            .as_deref()
            .ok_or_else(slots::missing_recipients)
    }
    /// Refuse a handle that cannot read the blobs of a write-only repository.
    pub fn check_read(&self) -> Result<()> {
        if self.write_only() && self.identities.is_empty() {
            return Err(data::read_capability_required(
                "reading backups of a write-only repository requires a recovery identity",
            ));
        }
        Ok(())
    }
    /// Whether this handle can read the blobs that the active epoch's recipients can. An
    /// identity of an earlier epoch alone cannot.
    pub fn reads_active_epoch(&self) -> bool {
        !self.write_only()
            || self
                .identities
                .iter()
                .any(|identity| self.descriptor.recipients.contains(&identity.fingerprint()))
    }
    /// Whether the stored key slots still hold exactly the active epoch's recipients.
    fn recipients_stored(&self, slots: &[Slot]) -> Result<bool> {
        let active = self.active();
        for slot in slots.iter().filter(|slot| slot.epoch == active.epoch) {
            if !slot.write_only() {
                return Err(slots::other_kind());
            }
            slot.check_tag(active)?;
        }
        Ok(active_recipients(&self.descriptor, slots)?.is_some())
    }
    #[cfg(test)]
    pub fn refuse_key_memory(&self, refuse: bool) {
        self.opened
            .refuse_memory
            .store(refuse, std::sync::atomic::Ordering::Relaxed);
    }
    /// A new data key for one writing operation.
    pub fn data_key(&self) -> Result<data::DataKey> {
        let active = self.active();
        data::DataKey::generate(active.repository, active.epoch, self.recipients()?)
    }
    /// The size limit of a stored blob with `plain` bytes of content.
    pub fn stored_limit(&self, plain: u64) -> Result<u64> {
        if self.write_only() {
            data::stored_limit(plain)
        } else {
            super::objects::stored_blob_limit(plain)
        }
    }
    /// The epoch of an authenticated blob that no manifest needs. A handle without an
    /// identity can authenticate only the header in a write-only repository.
    pub fn check_orphan(&self, stored: &[u8], id: &str) -> Result<u32> {
        if self.write_only() {
            let header = data::Header::parse(stored)?;
            header.verify(self.key(header.epoch)?, id)?;
            return Ok(header.epoch);
        }
        if stored.len() < 32 {
            return Err(super::objects::invalid("truncated encrypted orphan"));
        }
        let epoch = u32::from_le_bytes(stored[8..12].try_into().expect("header checked"));
        self.key(epoch)?.check_orphan(stored, id)?;
        Ok(epoch)
    }
    pub fn active(&self) -> &EpochKeys {
        self.keys[&self.descriptor.active()].as_ref()
    }
    pub fn key(&self, epoch: u32) -> Result<&EpochKeys> {
        self.keys
            .get(&epoch)
            .map(Arc::as_ref)
            .ok_or_else(slots::required)
    }
    pub fn open_blob(&self, stored: &[u8], id: &str, size: u64) -> Result<Vec<u8>> {
        if self.write_only() {
            self.check_read()?;
            let header = data::Header::parse(stored)?;
            let keys = self.key(header.epoch)?;
            header.verify(keys, id)?;
            let data = self
                .opened
                .data_key(&header, keys.repository, &self.identities)?;
            return keys.open_data_blob(&header, &data, id, size);
        }
        if stored.len() < 32 {
            return Err(super::objects::invalid("truncated encrypted blob header"));
        }
        let epoch = u32::from_le_bytes(stored[8..12].try_into().expect("header checked"));
        self.key(epoch)?.open_blob(stored, id, size)
    }
}

pub(crate) async fn read_bounded(
    store: &Arc<dyn ObjectStore>,
    key: &Key,
    limit: u64,
) -> Result<Vec<u8>> {
    read_bounded_optional(store, key, limit)
        .await?
        .ok_or_else(|| {
            BackupError::new(
                Code::RepositoryUnavailable,
                "required encrypted repository object is missing",
            )
        })
}

pub(super) async fn read_bounded_optional(
    store: &Arc<dyn ObjectStore>,
    key: &Key,
    limit: u64,
) -> Result<Option<Vec<u8>>> {
    let got = match store.get(key).await {
        Ok(got) => got,
        Err(error) if is_not_found(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if got.meta.size > limit {
        return Err(super::objects::invalid(
            "encrypted object exceeds stored-size limit",
        ));
    }
    let mut stream = got.into_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.try_next().await? {
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(super::objects::invalid(
                "encrypted object exceeds stored-size limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

pub(crate) fn slot_key(id: Uuid) -> Key {
    Key::from(format!("keys/{id}.json"))
}
pub(crate) async fn read_slots(store: &Arc<dyn ObjectStore>) -> Result<Vec<Slot>> {
    let listed = store
        .list(Some(&Key::from("keys")))
        .take(MAX_SLOTS + 1)
        .try_collect::<Vec<_>>()
        .await?;
    if listed.len() > MAX_SLOTS {
        return Err(slots::config("too many key slots"));
    }
    let mut out = Vec::new();
    for meta in listed {
        let id = meta
            .location
            .as_ref()
            .strip_prefix("keys/")
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| slots::config("invalid key slot object name"))?;
        let Some(bytes) =
            read_bounded_optional(store, &meta.location, MAX_SLOT_BYTES as u64).await?
        else {
            continue;
        };
        let slot = Slot::parse(&bytes)?;
        if slot.id != id {
            return Err(slots::config(
                "key slot identity does not match its object name",
            ));
        }
        out.push(slot);
    }
    Ok(out)
}

pub(super) fn unlock(
    repository: Uuid,
    descriptor: Descriptor,
    slots: &[Slot],
    options: &EncryptionOptions,
    known: &BTreeMap<u32, Arc<EpochKeys>>,
) -> Result<Snapshot> {
    options.check(false)?;
    options.policy.check_scheme(descriptor.scheme())?;
    if options.write_only && !descriptor.write_only {
        return Err(slots::config("the repository is not write-only"));
    }
    if !descriptor.write_only && !options.identities.is_empty() && !options.recovery_only() {
        return Err(slots::mixed_identity());
    }
    let epochs: HashSet<_> = descriptor.epochs.iter().map(|epoch| epoch.epoch).collect();
    // A passphrase label wraps at most one slot per epoch, which key addition
    // enforces. Refuse planted duplicates before any Argon2 work, so a writer to the
    // bucket cannot multiply the cost of an unlock.
    let mut phrases = HashSet::new();
    for slot in slots {
        if !epochs.contains(&slot.epoch) {
            return Err(slots::config("key slot refers to an unknown epoch"));
        }
        if slot.scheme()? != descriptor.scheme() {
            return Err(slots::config(
                "key slot belongs to another repository scheme",
            ));
        }
        if slot.write_only() != descriptor.write_only {
            return Err(slots::other_kind());
        }
        options.policy.check_slot(slot)?;
        if slot.is_passphrase() && !phrases.insert((slot.epoch, slot.label.as_str())) {
            return Err(slots::config(
                "several passphrase slots share one label in an epoch",
            ));
        }
    }
    // Master keys already unlocked by this handle stay valid: an epoch's key never
    // changes, and every slot that wraps it is bound to the repository and epoch.
    let mut keys: BTreeMap<u32, Arc<EpochKeys>> = known
        .iter()
        .filter(|(epoch, _)| epochs.contains(epoch))
        .map(|(epoch, key)| (*epoch, key.clone()))
        .collect();
    for slot in slots {
        if slot.is_passphrase() && keys.contains_key(&slot.epoch) {
            continue;
        }
        if let Some(key) = slot.open(repository, options)? {
            if let Some(previous) = keys.get(&slot.epoch) {
                if previous.master.as_ref() != key.master.as_ref() {
                    return Err(slots::config("slots disagree on the repository master key"));
                }
            } else {
                keys.insert(slot.epoch, Arc::new(key));
            }
        }
    }
    let Some(active) = keys.get(&descriptor.active()) else {
        return Err(BackupError::new(
            Code::WrongRepositoryKey,
            "the supplied key opens no active repository slot",
        )
        .with(
            "expectedKekIds",
            slots
                .iter()
                .filter(|slot| slot.epoch == descriptor.active())
                .map(|slot| slot.kek_id.clone())
                .collect::<Vec<_>>(),
        ));
    };
    descriptor.verify(active)?;
    // Anyone can wrap a key to a recipient's public key, so a holder of the master key
    // refuses a recipient slot that another holder did not make.
    for slot in slots {
        if let Some(key) = keys.get(&slot.epoch) {
            slot.check_tag(key)?;
        }
    }
    let mut identities = Vec::new();
    let mut recipients = Some(Vec::new());
    if descriptor.write_only {
        identities.clone_from(&options.identities);
        recipients = active_recipients(&descriptor, slots)?;
    }
    Ok(Snapshot {
        descriptor,
        keys,
        recipients,
        identities,
        opened: data::Opened::default(),
    })
}

/// The recipients in the active epoch's slots, whose tags are checked, in the order of
/// the descriptor's list. `None` if they are not exactly the listed ones.
fn active_recipients(descriptor: &Descriptor, slots: &[Slot]) -> Result<Option<Vec<Recipient>>> {
    let mut found = BTreeMap::new();
    for slot in slots.iter().filter(|s| s.epoch == descriptor.active()) {
        if let Some(recipient) = slot.write_only_recipient()? {
            let [hash] = slots::recipient_list(std::slice::from_ref(&recipient))
                .try_into()
                .expect("one recipient");
            if found.insert(hash, recipient).is_some() {
                return Ok(None);
            }
        }
    }
    let listed = descriptor
        .recipients
        .iter()
        .map(|hash| found.remove(hash))
        .collect::<Option<Vec<_>>>();
    Ok(listed.filter(|_| found.is_empty()))
}

pub(super) async fn unlock_async(
    repository: Uuid,
    descriptor: Descriptor,
    slots: Vec<Slot>,
    options: &EncryptionOptions,
    known: &BTreeMap<u32, Arc<EpochKeys>>,
) -> Result<Snapshot> {
    let options = options.clone();
    let known = known.clone();
    super::blocking(move || unlock(repository, descriptor, &slots, &options, &known)).await
}
pub(super) async fn wrap_slots(
    keys: Arc<EpochKeys>,
    options: &EncryptionOptions,
    write_only: bool,
) -> Result<Vec<Slot>> {
    let options = options.clone();
    let format = slots::slot_format(write_only);
    super::blocking(move || {
        let mut slots = Vec::new();
        for key in &options.keys {
            slots.push(Slot::local(&keys, key, format)?);
        }
        for key in &options.passphrases {
            slots.push(Slot::passphrase(&keys, key, format)?);
        }
        for key in &options.recipients {
            slots.push(Slot::recipient(&keys, key, format)?);
        }
        Ok(slots)
    })
    .await
}

/// Unlock the current marker's epochs. `dir` is the repository's local cache
/// directory, which holds the epoch floor. `known` holds master keys this handle
/// already unlocked, which are reused instead of opening their slots again.
pub(crate) async fn open_snapshot(
    store: &Arc<dyn ObjectStore>,
    id: Uuid,
    options: &EncryptionOptions,
    dir: Option<&std::path::Path>,
    known: &BTreeMap<u32, Arc<EpochKeys>>,
) -> Result<Snapshot> {
    for attempt in 0..8 {
        let marker =
            parse_marker(&read_bounded(store, &layout::marker_key(), MAX_SLOT_BYTES as u64).await?)
                .map_err(|_| slots::incompatible())?;
        if marker.id != id {
            return Err(slots::config("repository identity changed"));
        }
        let descriptor =
            Descriptor::parse(marker.encryption.as_ref().ok_or_else(slots::incompatible)?)?;
        super::floor::check(id, dir, &descriptor)?;
        let mut slots = read_slots(store).await?;
        if let Some(intent) = super::manage::read_rotation(store).await? {
            intent.check(id)?;
            if descriptor.active() == intent.previous_active() {
                // Only exactly registered immutable pending slots can be ignored while
                // the old epoch is still the publication visible to readers.
                for pending in &intent.slots {
                    if let Some(actual) = slots.iter().find(|slot| slot.id == pending.id)
                        && serde_json::to_vec(actual).ok() != serde_json::to_vec(pending).ok()
                    {
                        return Err(slots::config("pending rotation slot changed"));
                    }
                }
                slots.retain(|slot| !intent.slots.iter().any(|pending| pending.id == slot.id));
            }
        }
        if let Some(intent) = super::manage::read_retirement(store).await? {
            intent.check(id)?;
            if intent.published(&marker) {
                slots.retain(|slot| {
                    !(slot.epoch == intent.epoch && intent.slots.contains(&slot.id))
                });
            }
        }
        // Publication can complete between these reads for an unleased opener/list.
        // Re-read the marker and retry transient orphaned slot rows after intent cleanup.
        let latest = parse_marker(
            &read_bounded(store, &layout::marker_key(), MAX_SLOT_BYTES as u64).await?,
        )?;
        let listed = descriptor
            .epochs
            .iter()
            .map(|e| e.epoch)
            .collect::<HashSet<_>>();
        if latest != marker || slots.iter().any(|slot| !listed.contains(&slot.epoch)) {
            if attempt < 7 {
                tokio::task::yield_now().await;
                continue;
            }
            return Err(slots::config(
                "repository epoch metadata changed or contains an unknown slot",
            ));
        }
        let snapshot = unlock_async(id, descriptor, slots, options, known).await?;
        // A recovery identity cannot tell who made the slot it opens, so what it accepts
        // must not raise the floor that authenticated handles on this host rely on.
        if !options.recovery_only() {
            super::floor::record(id, dir, &snapshot.descriptor)?;
        }
        return Ok(snapshot);
    }
    unreachable!("bounded loop returns")
}

/// The resolved key inputs of one repository handle and the master keys they
/// unlocked. Master keys are kept for the handle's lifetime and refreshed only when
/// the marker's descriptor changes, so passphrase derivation and protected-page
/// allocation happen once per epoch rather than once per operation.
pub(crate) struct KeyState {
    pub options: EncryptionOptions,
    cache: tokio::sync::Mutex<Option<Arc<Snapshot>>>,
}
impl KeyState {
    pub fn new(options: EncryptionOptions) -> Self {
        Self {
            options,
            cache: tokio::sync::Mutex::new(None),
        }
    }
    /// The snapshot for the current marker. A cached snapshot is reused while the
    /// descriptor is unchanged. A changed descriptor is verified again in full. Adding a
    /// key slot does not change the descriptor, so a policy that restricts slots reads
    /// them again on every call.
    pub async fn snapshot(
        &self,
        store: &Arc<dyn ObjectStore>,
        id: Uuid,
        dir: Option<&std::path::Path>,
    ) -> Result<Arc<Snapshot>> {
        let marker = parse_marker(
            &read_bounded(store, &layout::marker_key(), MAX_SLOT_BYTES as u64).await?,
        )?;
        if marker.id != id {
            return Err(slots::config("repository identity changed"));
        }
        let descriptor =
            Descriptor::parse(marker.encryption.as_ref().ok_or_else(slots::incompatible)?)?;
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref()
            && cached.descriptor == descriptor
        {
            let cached = cached.clone();
            drop(cache);
            self.check_current_slots(store, &descriptor).await?;
            super::floor::check(id, dir, &descriptor)?;
            return Ok(cached);
        }
        let known = cache
            .as_ref()
            .map(|cached| cached.keys.clone())
            .unwrap_or_default();
        let fresh = Arc::new(open_snapshot(store, id, &self.options, dir, &known).await?);
        self.warn_other_recipients(&fresh.descriptor);
        *cache = Some(fresh.clone());
        Ok(fresh)
    }
    /// The snapshot for an operation that stores blobs. The cached snapshot does not show
    /// that a key slot was deleted or replaced, because that leaves the descriptor as it
    /// is. A write-only repository therefore reads its slots again and refuses the
    /// operation unless every recipient still has its slot. The caller holds the
    /// repository's lock, which excludes a rotation.
    pub async fn sealing_snapshot(
        &self,
        store: &Arc<dyn ObjectStore>,
        id: Uuid,
        dir: Option<&std::path::Path>,
    ) -> Result<Arc<Snapshot>> {
        let snapshot = self.snapshot(store, id, dir).await?;
        if !snapshot.write_only() {
            return Ok(snapshot);
        }
        if !snapshot.recipients_stored(&read_slots(store).await?)? {
            return Err(slots::missing_recipients());
        }
        if snapshot.recipients.is_some() {
            return Ok(snapshot);
        }
        // The slots were incomplete when this handle read them, and are restored now.
        let fresh = Arc::new(open_snapshot(store, id, &self.options, dir, &snapshot.keys).await?);
        fresh.recipients()?;
        *self.cache.lock().await = Some(fresh.clone());
        Ok(fresh)
    }
    /// Configured recipients take effect only with a new epoch, so say so when they are
    /// not the ones that this repository's data keys are wrapped to.
    fn warn_other_recipients(&self, descriptor: &Descriptor) {
        let configured: HashSet<_> = slots::recipient_list(&self.options.recipients)
            .into_iter()
            .collect();
        if descriptor.write_only
            && !configured.is_empty()
            && configured != descriptor.recipients.iter().cloned().collect()
        {
            tracing::warn!(
                target: "sparkles::backup",
                "the configured recipients differ from the write-only repository's; rotate its key to use them"
            );
        }
    }
    /// Check the stored slots of the descriptor's epochs against the policy. Slots of
    /// other epochs belong to a rotation or retirement in progress, and the descriptor
    /// that lists or drops them is verified in full once it is published.
    async fn check_current_slots(
        &self,
        store: &Arc<dyn ObjectStore>,
        descriptor: &Descriptor,
    ) -> Result<()> {
        let policy = self.options.policy;
        if !policy.restricts_slots() {
            return Ok(());
        }
        for slot in read_slots(store).await? {
            if descriptor.epochs.iter().any(|e| e.epoch == slot.epoch) {
                policy.check_slot(&slot)?;
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    format: u32,
    kind: String,
    marker: Marker,
    slots: Vec<Slot>,
}

pub(crate) async fn attach_or_init(
    store: &Arc<dyn ObjectStore>,
    cfg: &RepoConfig,
    env: &OpenEnv,
    keys: &KeyState,
    native_root: Option<&(std::path::PathBuf, Arc<std::fs::File>)>,
    repository_options: &crate::RepositoryOptions,
) -> Result<Marker> {
    let options = &keys.options;
    options.check(false)?;
    match store.get(&layout::marker_key()).await {
        Ok(got) => {
            if got.meta.size > MAX_SLOT_BYTES as u64 {
                return Err(slots::incompatible());
            }
            drop(got);
            return attach_published(store, env, keys).await;
        }
        Err(error) if is_not_found(&error) => {}
        Err(error) => return Err(error.into()),
    }
    if cfg.readonly || !env.init {
        return Err(BackupError::new(
            Code::NotARepository,
            "no encrypted repository marker",
        ));
    }
    if !cfg.conditional_writes {
        return Err(slots::config(
            "encrypted initialization requires conditional writes",
        ));
    }
    let intent_key = Key::from(INIT);
    let mut intent = read_bounded_optional(store, &intent_key, MAX_INIT_BYTES)
        .await?
        .map(|bytes| {
            serde_json::from_slice::<Intent>(&bytes)
                .map_err(|_| slots::config("invalid encrypted initialization intent"))
        })
        .transpose()?;
    if intent.is_none() && store.list(None).try_next().await?.is_some() {
        // Another initializer may publish between our first GET and LIST.
        if marker_exists(store).await? {
            return attach_published(store, env, keys).await;
        }
        match read_bounded_optional(store, &intent_key, MAX_INIT_BYTES).await? {
            Some(bytes) => {
                intent = Some(
                    serde_json::from_slice(&bytes)
                        .map_err(|_| slots::config("invalid concurrent initialization intent"))?,
                )
            }
            None => {
                // Publication may finish and remove its intent after the marker probe.
                if marker_exists(store).await? {
                    return attach_published(store, env, keys).await;
                }
                return Err(BackupError::new(
                    Code::NotARepository,
                    "repository prefix contains unrelated objects",
                ));
            }
        }
    }
    // The intent this call wrote, which it removes again if another initializer won.
    let mut created = None;
    if intent.is_none() {
        options.check(true)?;
        options.policy.check_scheme(Scheme::CURRENT)?;
        let repository = Uuid::new_v4();
        let master =
            EpochKeys::with_scheme(Scheme::CURRENT, repository, 1, primitive::random_key()?)?;
        let mut descriptor = Descriptor::new();
        if options.write_only {
            descriptor.write_only = true;
            descriptor.recipients = slots::recipient_list(&options.recipients);
        }
        descriptor.sign(&master)?;
        let slots = wrap_slots(Arc::new(master), options, options.write_only).await?;
        let mut marker = Marker::new(repository, crate::now_rfc3339());
        marker.configure(repository_options);
        marker.hash = descriptor.ids.clone();
        marker.encryption = Some(serde_json::to_value(descriptor).expect("serializes"));
        let proposed = Intent {
            format: 1,
            kind: "sparkles-repo-initialization".into(),
            marker,
            slots,
        };
        let body = serde_json::to_vec(&proposed)
            .map_err(|_| slots::config("cannot serialize initialization intent"))?;
        match store
            .put_opts(
                &intent_key,
                PutPayload::from(body.clone()),
                PutOptions::from(PutMode::Create),
            )
            .await
        {
            Ok(_) => {
                created = Some((proposed.marker.id, body));
                intent = Some(proposed);
            }
            Err(error) if is_already_exists(&error) => {
                if let Some(bytes) =
                    read_bounded_optional(store, &intent_key, MAX_INIT_BYTES).await?
                {
                    intent =
                        Some(serde_json::from_slice(&bytes).map_err(|_| {
                            slots::config("invalid concurrent initialization intent")
                        })?);
                } else {
                    return attach_published(store, env, keys).await;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    // An initializer can finish and remove INIT while this caller is wrapping its
    // keys. Creating a fresh intent afterward does not supersede its durable marker.
    match published_initialization_winner(store, cfg, env, keys, native_root).await {
        Ok(Some(winner)) => return Ok(winner),
        Ok(None) => {}
        Err(error) => {
            if let Some((id, body)) = created {
                discard_superseded_intent(store, &intent_key, id, &body).await;
            }
            return Err(error);
        }
    }
    let intent = intent.expect("created or recovered");
    if intent.format != 1
        || intent.kind != "sparkles-repo-initialization"
        || intent.slots.is_empty()
        || intent.slots.len() > MAX_SLOTS
    {
        return Err(slots::config("invalid encrypted initialization intent"));
    }
    intent.marker.check().map_err(|_| slots::incompatible())?;
    let descriptor = Descriptor::parse(
        intent
            .marker
            .encryption
            .as_ref()
            .ok_or_else(slots::incompatible)?,
    )?;
    let mut checked = Vec::new();
    for slot in &intent.slots {
        checked.push(Slot::parse(
            &serde_json::to_vec(slot).map_err(|_| slots::config("invalid initialization slot"))?,
        )?);
    }
    unlock_async(
        intent.marker.id,
        descriptor,
        checked.clone(),
        options,
        &BTreeMap::new(),
    )
    .await?;
    let allowed: HashSet<_> = checked
        .iter()
        .map(|slot| slot_key(slot.id))
        .chain([intent_key.clone()])
        .collect();
    let mut listed = store.list(None);
    while let Some(meta) = listed.try_next().await? {
        if !allowed.contains(&meta.location) && meta.location != layout::marker_key() {
            // Publication can also race the preceding marker check and this LIST.
            // Ordinary objects belonging to an authenticated winner are valid.
            drop(listed);
            if let Some(winner) =
                published_initialization_winner(store, cfg, env, keys, native_root).await?
            {
                return Ok(winner);
            }
            return Err(BackupError::new(
                Code::NotARepository,
                "initialization prefix contains unrelated objects",
            ));
        }
    }
    drop(listed);
    for slot in checked {
        put_slot(store, &slot).await?;
    }
    match store
        .put_opts(
            &layout::marker_key(),
            PutPayload::from(intent.marker.to_bytes()),
            PutOptions::from(PutMode::Create),
        )
        .await
    {
        Ok(_) => {}
        Err(error) if is_already_exists(&error) => {}
        Err(error) => return Err(error.into()),
    }
    let winner = attach_published(store, env, keys).await?;
    if winner.id != intent.marker.id {
        return Err(slots::config("repository initialization identity changed"));
    }
    finalize_initialization(store, &intent_key, cfg, native_root).await?;
    Ok(winner)
}

async fn marker_exists(store: &Arc<dyn ObjectStore>) -> Result<bool> {
    match store.head(&layout::marker_key()).await {
        Ok(_) => Ok(true),
        Err(error) if is_not_found(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Unlock the repository whose marker is published.
async fn attach_published(
    store: &Arc<dyn ObjectStore>,
    env: &OpenEnv,
    keys: &KeyState,
) -> Result<Marker> {
    let marker =
        parse_marker(&read_bounded(store, &layout::marker_key(), MAX_SLOT_BYTES as u64).await?)?;
    unlock_published(store, env, keys, &marker).await?;
    Ok(marker)
}

async fn unlock_published(
    store: &Arc<dyn ObjectStore>,
    env: &OpenEnv,
    keys: &KeyState,
    marker: &Marker,
) -> Result<()> {
    if marker.encryption.as_ref().is_none_or(|v| v.is_null()) {
        return Err(slots::config(
            "encryption cannot be enabled on an existing plaintext repository",
        ));
    }
    let dir = env
        .cache_dir
        .as_ref()
        .map(|d| d.join(marker.id.to_string()));
    keys.snapshot(store, marker.id, dir.as_deref()).await?;
    Ok(())
}

/// Remove the intent this caller wrote for repository `id` after another initializer had
/// already published another repository's marker, when this caller cannot open that one.
/// The published marker makes the intent dead, and nobody else would remove it. An intent
/// that is not this caller's stays. Failures are ignored, since the caller reports why it
/// could not open the winner.
async fn discard_superseded_intent(store: &Arc<dyn ObjectStore>, key: &Key, id: Uuid, body: &[u8]) {
    let published = read_bounded(store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
        .await
        .and_then(|bytes| parse_marker(&bytes));
    if !published.is_ok_and(|marker| marker.id != id) {
        return;
    }
    if let Ok(Some(current)) = read_bounded_optional(store, key, MAX_INIT_BYTES).await
        && current == body
    {
        let _ = store.delete(key).await;
    }
}

async fn published_initialization_winner(
    store: &Arc<dyn ObjectStore>,
    cfg: &RepoConfig,
    env: &OpenEnv,
    keys: &KeyState,
    native_root: Option<&(std::path::PathBuf, Arc<std::fs::File>)>,
) -> Result<Option<Marker>> {
    let Some(bytes) =
        read_bounded_optional(store, &layout::marker_key(), MAX_SLOT_BYTES as u64).await?
    else {
        return Ok(None);
    };
    let marker = parse_marker(&bytes)?;
    unlock_published(store, env, keys, &marker).await?;
    // Authenticate before removing the intent, and retain the native durability
    // fence without replacing a marker which may already have been rotated.
    finalize_initialization(store, &Key::from(INIT), cfg, native_root).await?;
    Ok(Some(marker))
}

async fn finalize_initialization(
    store: &Arc<dyn ObjectStore>,
    intent_key: &Key,
    cfg: &RepoConfig,
    native_root: Option<&(std::path::PathBuf, Arc<std::fs::File>)>,
) -> Result<()> {
    if let Some((root, directory)) = native_root {
        let (root, directory) = (root.clone(), directory.clone());
        let configured = cfg
            .path
            .clone()
            .ok_or_else(|| slots::config("native filesystem path missing"))?;
        tokio::task::spawn_blocking(move || {
            if std::fs::canonicalize(configured)? != root {
                return Err(slots::config(
                    "configured filesystem repository root changed",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let pinned = directory.metadata()?;
                let actual = std::fs::symlink_metadata(&root)?;
                if pinned.dev() != actual.dev() || pinned.ino() != actual.ino() {
                    return Err(slots::config(
                        "native filesystem repository root identity changed",
                    ));
                }
            }
            // Fence the current winner without rewriting a stale initial marker
            // over a concurrently rotated repository.
            super::manage::local::sync_directory(&root, &directory)
        })
        .await
        .map_err(|_| {
            BackupError::new(
                Code::Internal,
                "initialization directory sync worker failed",
            )
        })??;
    }
    let _ = store.delete(intent_key).await;
    Ok(())
}

pub(crate) async fn put_slot(store: &Arc<dyn ObjectStore>, slot: &Slot) -> Result<()> {
    let bytes = serde_json::to_vec(slot).map_err(|_| slots::config("cannot serialize key slot"))?;
    match store
        .put_opts(
            &slot_key(slot.id),
            PutPayload::from(bytes.clone()),
            PutOptions::from(PutMode::Create),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if is_already_exists(&error) => {
            if read_bounded(store, &slot_key(slot.id), MAX_SLOT_BYTES as u64).await? == bytes {
                Ok(())
            } else {
                Err(slots::config(
                    "immutable key slot already exists with different contents",
                ))
            }
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[path = "repository_tests.rs"]
mod tests;
