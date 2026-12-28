//! Exclusive key management. Rotation publishes immutable wrapped slots before
//! changing the marker; a durable intent makes every interruption recoverable.
use super::{
    objects::{EpochKeys, MAX_PIECE_BYTES},
    primitive,
    recipients::Recipient,
    repository::{self},
    slots::{
        self, Descriptor, EncryptionOptions, Epoch, KeySlotSummary, LocalKey, Passphrase, Slot,
    },
};
use crate::{
    BackupError, Code, Ctl, LockKind, LockOperation, Repository, Result,
    layout::{self, Marker},
    lock,
};
use futures::TryStreamExt;
use object_store::{
    ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion, path::Path as Key,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[path = "local.rs"]
pub(super) mod local;

struct KeyGuard {
    lease: Arc<lock::LockGuard>,
    local: Option<local::Guard>,
    owned: crate::LockObject,
}
impl KeyGuard {
    async fn release(self) -> Result<()> {
        match Arc::try_unwrap(self.lease) {
            Ok(lease) => lease.release().await,
            // A dropped publication can still own this lease while syncing.
            Err(lease) => {
                drop(lease);
                Ok(())
            }
        }
    }
    async fn finish<T>(self, result: Result<T>) -> Result<T> {
        // Explicit cleanup survives short-lived caller runtimes on error as well
        // as success. Preserve the operation error if release also fails.
        let released = self.release().await;
        result.and_then(|value| released.map(|()| value))
    }
}

const ROTATION: &str = "sparkles-repo-rotation.json";
const MAX_ROTATION_BYTES: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rotation {
    format: u32,
    kind: String,
    previous: Marker,
    next: Marker,
    pub slots: Vec<Slot>,
}
impl Rotation {
    pub fn previous_active(&self) -> u32 {
        Descriptor::parse(self.previous.encryption.as_ref().expect("validated"))
            .expect("validated")
            .active()
    }
    pub fn check(&self, id: Uuid) -> Result<()> {
        if self.format != 1
            || self.kind != "sparkles-repo-rotation"
            || self.previous.id != id
            || self.next.id != id
            || self.slots.is_empty()
            || self.slots.len() > slots::MAX_SLOTS
        {
            return Err(slots::config("invalid rotation intent"));
        }
        self.previous.check().map_err(|_| slots::incompatible())?;
        self.next.check().map_err(|_| slots::incompatible())?;
        let mut unchanged = self.previous.clone();
        unchanged.encryption = self.next.encryption.clone();
        if unchanged != self.next {
            return Err(slots::config(
                "key intent changes immutable repository metadata",
            ));
        }
        let old = Descriptor::parse(
            self.previous
                .encryption
                .as_ref()
                .ok_or_else(slots::incompatible)?,
        )?;
        let new = Descriptor::parse(
            self.next
                .encryption
                .as_ref()
                .ok_or_else(slots::incompatible)?,
        )?;
        if new.scheme != old.scheme
            || new.write_only != old.write_only
            || new.active() <= old.epochs.iter().map(|e| e.epoch).max().unwrap_or(0)
            || new.epochs.len() != old.epochs.len() + 1
            || old.epochs.iter().any(|e| {
                !new.epochs
                    .iter()
                    .any(|n| n.epoch == e.epoch && n.state == "retired" && n.created == e.created)
            })
        {
            return Err(slots::config(
                "rotation epochs do not extend the previous marker",
            ));
        }
        let mut ids = std::collections::HashSet::new();
        for slot in &self.slots {
            Slot::parse(
                &serde_json::to_vec(slot).map_err(|_| slots::config("invalid rotation slot"))?,
            )?;
            if slot.epoch != new.active() || !ids.insert(slot.id) {
                return Err(slots::config("invalid rotation slot epoch or identity"));
            }
        }
        Ok(())
    }
}
pub(super) async fn read_rotation(store: &Arc<dyn ObjectStore>) -> Result<Option<Rotation>> {
    repository::read_bounded_optional(store, &Key::from(ROTATION), MAX_ROTATION_BYTES)
        .await?
        .map(|bytes| {
            serde_json::from_slice(&bytes).map_err(|_| slots::config("invalid rotation intent"))
        })
        .transpose()
}

const RETIREMENT: &str = "sparkles-repo-retirement.json";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Retirement {
    previous: Marker,
    next: Marker,
    pub epoch: u32,
    pub slots: Vec<Uuid>,
}
impl Retirement {
    pub fn check(&self, id: Uuid) -> Result<()> {
        self.previous.check().map_err(|_| slots::incompatible())?;
        self.next.check().map_err(|_| slots::incompatible())?;
        let mut unchanged = self.previous.clone();
        unchanged.encryption = self.next.encryption.clone();
        if unchanged != self.next {
            return Err(slots::config(
                "key intent changes immutable repository metadata",
            ));
        }
        let old = Descriptor::parse(
            self.previous
                .encryption
                .as_ref()
                .ok_or_else(slots::incompatible)?,
        )?;
        let new = Descriptor::parse(
            self.next
                .encryption
                .as_ref()
                .ok_or_else(slots::incompatible)?,
        )?;
        // The tag changes with the epoch list, so compare the unsigned descriptors.
        let mut expected = old.unsigned();
        expected.epochs.retain(|e| e.epoch != self.epoch);
        let new = new.unsigned();
        if self.previous.id != id
            || self.next.id != id
            || self.epoch == old.active()
            || old.epochs.len() != new.epochs.len() + 1
            || self.slots.is_empty()
            || self.slots.len() > slots::MAX_SLOTS
            || self
                .slots
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len()
                != self.slots.len()
            || serde_json::to_value(expected).ok() != serde_json::to_value(new).ok()
        {
            return Err(slots::config("invalid epoch retirement intent"));
        }
        Ok(())
    }
    pub fn published(&self, current: &Marker) -> bool {
        current.to_bytes() == self.next.to_bytes()
    }
}
pub(super) async fn read_retirement(store: &Arc<dyn ObjectStore>) -> Result<Option<Retirement>> {
    repository::read_bounded_optional(store, &Key::from(RETIREMENT), MAX_ROTATION_BYTES)
        .await?
        .map(|bytes| {
            serde_json::from_slice(&bytes).map_err(|_| slots::config("invalid retirement intent"))
        })
        .transpose()
}

async fn retirement_targets(repo: &Repository, intent: &Retirement) -> Result<Vec<Slot>> {
    let mut targets = Vec::new();
    for id in &intent.slots {
        if let Some(bytes) = repository::read_bounded_optional(
            &repo.store,
            &repository::slot_key(*id),
            slots::MAX_SLOT_BYTES as u64,
        )
        .await?
        {
            let slot = Slot::parse(&bytes)?;
            if slot.id != *id || slot.epoch != intent.epoch {
                return Err(slots::config(
                    "retirement target does not belong to the retired epoch",
                ));
            }
            targets.push(slot);
        }
    }
    let options = repo.encryption_options()?.clone();
    let repository = repo.marker.id;
    super::blocking(move || {
        for slot in &targets {
            // Offline recovery credentials need not be present to retire an epoch.
            // Authenticate available wraps; validate all target identities before deletion.
            let _ = slot.open(repository, &options)?;
        }
        Ok(targets)
    })
    .await
}

async fn recover_retirement(repo: &Repository, guard: &KeyGuard, ctl: &Ctl) -> Result<()> {
    let Some(intent) = read_retirement(&repo.store).await? else {
        return Ok(());
    };
    intent.check(repo.marker.id)?;
    let (current, _) = marker(&repo.store).await?;
    if !intent.published(&current) {
        if current.to_bytes() != intent.previous.to_bytes() {
            return Err(slots::config("retirement intent disagrees with marker"));
        }
        // The authenticated no-reference proof was made while this exclusive lease
        // was held. On a pre-publication crash abandon it and perform a fresh proof.
        repo.store.delete(&Key::from(RETIREMENT)).await?;
        return Ok(());
    }
    if guard.local.is_some() {
        publish(repo, guard, &intent.previous, &intent.next, ctl).await?;
    }
    let targets = retirement_targets(repo, &intent).await?;
    for slot in targets {
        ctl.check()?;
        repo.store.delete(&repository::slot_key(slot.id)).await?;
    }
    repo.store.delete(&Key::from(RETIREMENT)).await?;
    Ok(())
}

async fn marker(store: &Arc<dyn ObjectStore>) -> Result<(Marker, UpdateVersion)> {
    let got = store.get(&layout::marker_key()).await?;
    if got.meta.size > slots::MAX_SLOT_BYTES as u64 {
        return Err(slots::incompatible());
    }
    let version = UpdateVersion {
        e_tag: got.meta.e_tag.clone(),
        version: got.meta.version.clone(),
    };
    let mut bytes = Vec::new();
    let mut stream = got.into_stream();
    while let Some(chunk) = stream.try_next().await? {
        if bytes.len().saturating_add(chunk.len()) > slots::MAX_SLOT_BYTES {
            return Err(slots::incompatible());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((
        Marker::parse(&bytes).map_err(|_| slots::incompatible())?,
        version,
    ))
}
async fn publish(
    repo: &Repository,
    guard: &KeyGuard,
    previous: &Marker,
    next: &Marker,
    ctl: &Ctl,
) -> Result<()> {
    let prepared = if let Some(local) = &guard.local {
        Some(local.prepare(next, ctl).await?)
    } else {
        None
    };
    let (current, version) = marker(&repo.store).await?;
    if let Some(local) = &guard.local {
        local.verify_lease(repo, &guard.lease, &guard.owned).await?;
    }
    ctl.check()?;
    if current.to_bytes() == next.to_bytes() {
        // An earlier rename may have succeeded while directory sync failed. Native
        // recovery must establish durability before it can remove the intent.
        if let Some(prepared) = prepared {
            return prepared.publish(ctl, guard.lease.clone()).await;
        }
        return Ok(());
    }
    if current.to_bytes() != previous.to_bytes() {
        return Err(slots::config(
            "repository marker changed during key management",
        ));
    }
    if let Some(prepared) = prepared {
        return prepared.publish(ctl, guard.lease.clone()).await;
    }
    repo.store
        .put_opts(
            &layout::marker_key(),
            PutPayload::from(next.to_bytes()),
            PutOptions::from(PutMode::Update(version)),
        )
        .await?;
    Ok(())
}

async fn recover(
    repo: &Repository,
    guard: &KeyGuard,
    options: &EncryptionOptions,
    ctl: &Ctl,
) -> Result<bool> {
    let Some(intent) = read_rotation(&repo.store).await? else {
        return Ok(false);
    };
    intent.check(repo.marker.id)?;
    let (current, _) = marker(&repo.store).await?;
    if current.to_bytes() != intent.previous.to_bytes()
        && current.to_bytes() != intent.next.to_bytes()
    {
        return Err(slots::config(
            "rotation intent disagrees with repository marker",
        ));
    }
    let mut slots = repository::read_slots(&repo.store).await?;
    for proposed in &intent.slots {
        if let Some(actual) = slots.iter().find(|slot| slot.id == proposed.id) {
            if serde_json::to_vec(actual).ok() != serde_json::to_vec(proposed).ok() {
                return Err(slots::config("pending rotation slot changed"));
            }
        } else {
            slots.push(proposed.clone());
        }
    }
    let snapshot = repository::unlock_async(
        repo.marker.id,
        Descriptor::parse(
            intent
                .next
                .encryption
                .as_ref()
                .ok_or_else(slots::incompatible)?,
        )?,
        slots,
        options,
        &std::collections::BTreeMap::new(),
    )
    .await?;
    snapshot.recipients()?;
    for slot in &intent.slots {
        ctl.check()?;
        repository::put_slot(&repo.store, slot).await?;
    }
    ctl.check()?;
    publish(repo, guard, &intent.previous, &intent.next, ctl).await?;
    super::floor::raise(
        repo.marker.id,
        repo.cache.dir.as_deref(),
        &snapshot.descriptor,
    );
    repo.store.delete(&Key::from(ROTATION)).await?;
    Ok(true)
}

/// One input of [`Repository::key_add_input`].
enum NewKey {
    Local(LocalKey),
    Passphrase(Passphrase),
    Recipient(Recipient),
}
impl NewKey {
    fn label(&self) -> &str {
        match self {
            Self::Local(key) => &key.label,
            Self::Passphrase(key) => &key.label,
            Self::Recipient(key) => &key.label,
        }
    }
    fn check(&self, policy: slots::KeyPolicy) -> Result<()> {
        match self {
            Self::Local(_) => Ok(()),
            Self::Passphrase(_) => policy.check_passphrase(),
            Self::Recipient(key) => policy.check_suite(key.suite()),
        }
    }
    fn wrap(&self, keys: &EpochKeys, format: u32) -> Result<Slot> {
        match self {
            Self::Local(key) => Slot::local(keys, key, format),
            Self::Passphrase(key) => Slot::passphrase(keys, key, format),
            Self::Recipient(key) => Slot::recipient(keys, key, format),
        }
    }
    /// Check that a slot which already has this label wraps `keys` to this input.
    fn check_prior(&self, repository: Uuid, prior: &Slot, keys: &EpochKeys) -> Result<()> {
        let mut supplied = EncryptionOptions::default();
        match self {
            Self::Local(key) => supplied.keys.push(key.clone()),
            Self::Passphrase(key) => supplied.passphrases.push(key.clone()),
            Self::Recipient(key) => {
                if prior.kek_id != key.kek_id() {
                    return Err(slots::config(
                        "key label already exists for a different key",
                    ));
                }
                // The public key cannot open the wrap. The tag shows that a holder of
                // this master key made it.
                return prior.check_tag(keys);
            }
        }
        let recovered = prior
            .open(repository, &supplied)?
            .ok_or_else(|| slots::config("key label already exists for a different key"))?;
        if recovered.master.as_ref() != keys.master.as_ref() {
            return Err(slots::config("key label wraps a different master key"));
        }
        Ok(())
    }
}

impl Repository {
    fn encryption_options(&self) -> Result<&EncryptionOptions> {
        match &self.key_options {
            crate::security::KeyOptions::Local(keys) => Ok(&keys.options),
            _ => Err(slots::config("repository is not encrypted")),
        }
    }
    async fn key_guard(&self, operation: LockOperation, ctl: &Ctl) -> Result<KeyGuard> {
        if self.readonly() {
            return Err(crate::repo::read_only(&self.config.name));
        }
        if !self.config.conditional_writes {
            return Err(slots::config("key management requires conditional writes"));
        }
        let options = self.encryption_options()?;
        let local = local::Guard::acquire(self, ctl).await?;
        let lease = lock::acquire(self, LockKind::Exclusive, operation, ctl).await?;
        let checked = async {
            let key = layout::lock_key(
                lease
                    .id()
                    .ok_or_else(|| slots::config("exclusive key lease is missing"))?,
            );
            let bytes =
                repository::read_bounded(&self.store, &key, slots::MAX_SLOT_BYTES as u64).await?;
            let owned: crate::LockObject = serde_json::from_slice(&bytes)
                .map_err(|_| slots::config("invalid exclusive key lease"))?;
            if owned.kind != LockKind::Exclusive
                || owned.holder.pid != std::process::id()
                || owned.holder.server != self.env.server_id
                || owned.operation != operation
            {
                return Err(slots::config("exclusive key lease ownership changed"));
            }
            Ok(owned)
        }
        .await;
        let owned = match checked {
            Ok(owned) => owned,
            Err(error) => {
                let _ = lease.release().await;
                return Err(error);
            }
        };
        let guard = KeyGuard {
            lease: Arc::new(lease),
            local,
            owned,
        };
        let recovered = async {
            recover_retirement(self, &guard, ctl).await?;
            if !matches!(operation, LockOperation::KeyRotate) {
                recover(self, &guard, options, ctl).await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = recovered {
            return guard.finish(Err(error)).await;
        }
        Ok(guard)
    }
    /// Public metadata only; wrapped keys, nonces and KDF secrets are excluded.
    pub async fn key_list(&self) -> Result<Vec<KeySlotSummary>> {
        self.encryption_options()?;
        self.security().await?;
        let mut slots: Vec<_> = repository::read_slots(&self.store)
            .await?
            .iter()
            .map(Slot::summary)
            .collect();
        slots.sort_by_key(|s| (s.epoch, s.id));
        Ok(slots)
    }
    /// Add an independent recovery key to every readable epoch, without changing IDs.
    pub async fn key_add(&self, key: &LocalKey, ctl: &Ctl) -> Result<Vec<KeySlotSummary>> {
        self.key_add_input(NewKey::Local(key.clone()), ctl).await
    }
    /// Add a passphrase recovery slot to every readable epoch. Retries authenticate
    /// existing labels using their stored salt instead of creating duplicate slots.
    pub async fn key_add_passphrase(
        &self,
        key: &Passphrase,
        ctl: &Ctl,
    ) -> Result<Vec<KeySlotSummary>> {
        self.key_add_input(NewKey::Passphrase(key.clone()), ctl)
            .await
    }
    /// Wrap every readable epoch to a recipient's public key. A later rotation wraps the
    /// new epoch only to the recipients that the handle was opened with, so a recipient
    /// known only from this call must be added again. The recipients of a write-only
    /// repository change only with its epoch, so [`Self::key_rotate`] adds them there.
    pub async fn key_add_recipient(
        &self,
        key: &Recipient,
        ctl: &Ctl,
    ) -> Result<Vec<KeySlotSummary>> {
        self.key_add_input(NewKey::Recipient(key.clone()), ctl)
            .await
    }
    async fn key_add_input(&self, new: NewKey, ctl: &Ctl) -> Result<Vec<KeySlotSummary>> {
        slots::check_label(new.label())?;
        new.check(self.encryption_options()?.policy)?;
        let guard = self.key_guard(LockOperation::KeyAdd, ctl).await?;
        let result = async {
            let snapshot = self.security().await?.sealed.expect("encrypted");
            if snapshot.keys.len() != snapshot.descriptor.epochs.len() {
                return Err(slots::required());
            }
            if snapshot.write_only() && matches!(new, NewKey::Recipient(_)) {
                return Err(slots::config(
                    "the recipients of a write-only repository change only when its key is rotated",
                ));
            }
            let format = slots::slot_format(snapshot.write_only());
            let existing = repository::read_slots(&self.store).await?;
            let repository = self.marker.id;
            let count = existing.len();
            let planned = super::blocking(move || {
                let mut planned = Vec::new();
                for keys in snapshot.keys.values() {
                    let prior = existing
                        .iter()
                        .filter(|slot| slot.label == new.label() && slot.epoch == keys.epoch)
                        .collect::<Vec<_>>();
                    if prior.len() > 1 {
                        return Err(slots::config("duplicate key labels in an epoch"));
                    }
                    if let Some(prior) = prior.first() {
                        new.check_prior(repository, prior, keys)?;
                        planned.push(((*prior).clone(), false));
                    } else {
                        planned.push((new.wrap(keys, format)?, true));
                    }
                }
                Ok(planned)
            })
            .await?;
            if count + planned.iter().filter(|(_, new)| *new).count() > slots::MAX_SLOTS {
                return Err(slots::config("too many key slots"));
            }
            let mut out = Vec::new();
            for (slot, new) in planned {
                ctl.check()?;
                if new {
                    repository::put_slot(&self.store, &slot).await?;
                }
                out.push(slot.summary());
            }
            Ok(out)
        }
        .await;
        guard.finish(result).await
    }
    /// Refuse removing an epoch's last slot, including historical readable epochs.
    pub async fn key_remove(&self, id: Uuid, ctl: &Ctl) -> Result<bool> {
        let guard = self.key_guard(LockOperation::KeyRemove, ctl).await?;
        let result = async {
            let snapshot = self.security().await?.sealed.expect("encrypted");
            let slots = repository::read_slots(&self.store).await?;
            let Some(remove) = slots.iter().find(|s| s.id == id) else {
                return Ok(false);
            };
            if snapshot.write_only() && remove.kem.is_some() {
                return Err(slots::config(
                    "the recipients of a write-only repository change only when its key is rotated",
                ));
            }
            if slots.iter().filter(|s| s.epoch == remove.epoch).count() <= 1 {
                return Err(BackupError::new(
                    Code::LastKeySlot,
                    "cannot remove an epoch's last recovery slot",
                ));
            }
            // Require a remaining slot usable by this caller, keeping this handle useful.
            let options = self.encryption_options()?.clone();
            let repository = self.marker.id;
            let remaining = slots
                .iter()
                .filter(|s| s.epoch == remove.epoch && s.id != id)
                .cloned()
                .collect::<Vec<_>>();
            let usable = super::blocking(move || {
                Ok(remaining
                    .iter()
                    .map(|slot| slot.open(repository, &options))
                    .collect::<Result<Vec<_>>>()?
                    .iter()
                    .any(Option::is_some))
            })
            .await?;
            if !usable {
                return Err(BackupError::new(
                    Code::LastKeySlot,
                    "no remaining usable recovery slot for this epoch",
                ));
            }
            snapshot.key(remove.epoch)?;
            ctl.check()?;
            self.store.delete(&repository::slot_key(id)).await?;
            Ok(true)
        }
        .await;
        guard.finish(result).await
    }
    /// Publish a new master-key epoch. A repeated call resumes an interrupted rotation.
    ///
    /// The new epoch of a write-only repository has the recipients this handle was opened
    /// with, or the current ones if it was opened with none. Backups of older epochs stay
    /// readable only with the identities they were written for.
    pub async fn key_rotate(&self, ctl: &Ctl) -> Result<u32> {
        let guard = self.key_guard(LockOperation::KeyRotate, ctl).await?;
        let result = async {
            let options = self.encryption_options()?;
            if recover(self, &guard, options, ctl).await? {
                let epoch = self.security().await?.epoch().expect("encrypted");
                return Ok(epoch);
            }
            let snapshot = self.security().await?.sealed.expect("encrypted");
            let mut wrapping = options.clone();
            let write_only = snapshot.write_only();
            if write_only {
                // Identities read data and take no part here. Their labels may repeat
                // those of the recipients.
                wrapping.identities.clear();
                if wrapping.recipients.is_empty() {
                    wrapping.recipients = snapshot.recipients()?.to_vec();
                }
                slots::check_distinct(&wrapping.recipients)?;
                wrapping.check(false)?;
            }
            let options = &wrapping;
            let existing = repository::read_slots(&self.store).await?;
            let count = options.keys.len() + options.passphrases.len() + options.recipients.len();
            if existing.len() + count > slots::MAX_SLOTS
                || snapshot.descriptor.epochs.len() >= slots::MAX_SLOTS
            {
                return Err(slots::config("too many key slots or epochs"));
            }
            let epoch = snapshot
                .descriptor
                .epochs
                .iter()
                .map(|e| e.epoch)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| slots::config("epoch number exhausted"))?;
            let keys = EpochKeys::with_scheme(
                snapshot.descriptor.scheme(),
                self.marker.id,
                epoch,
                primitive::random_key()?,
            )?;
            let mut descriptor = snapshot.descriptor.clone();
            for old in &mut descriptor.epochs {
                old.state = "retired".into();
            }
            descriptor.epochs.push(Epoch {
                epoch,
                state: "active".into(),
                created: crate::now_rfc3339(),
            });
            if write_only {
                descriptor.recipients = slots::recipient_list(&options.recipients);
            }
            descriptor.sign(&keys)?;
            let keys = Arc::new(keys);
            let slots = repository::wrap_slots(keys.clone(), options, write_only).await?;
            // Unlock the state this rotation would publish, as `recover` does below.
            // After the intent is stored, a slot that the policy or an authentication
            // check refuses would leave the intent behind and block key management.
            let mut proposed = existing;
            proposed.extend(slots.iter().cloned());
            repository::unlock_async(
                self.marker.id,
                descriptor.clone(),
                proposed,
                options,
                &std::collections::BTreeMap::from([(epoch, keys)]),
            )
            .await?;
            let (previous, _) = marker(&self.store).await?;
            let mut next = previous.clone();
            next.encryption = Some(serde_json::to_value(descriptor).expect("serializes"));
            let intent = Rotation {
                format: 1,
                kind: "sparkles-repo-rotation".into(),
                previous,
                next,
                slots,
            };
            intent.check(self.marker.id)?;
            ctl.check()?;
            self.store
                .put_opts(
                    &Key::from(ROTATION),
                    PutPayload::from(
                        serde_json::to_vec(&intent)
                            .map_err(|_| slots::config("cannot serialize rotation intent"))?,
                    ),
                    PutOptions::from(PutMode::Create),
                )
                .await?;
            recover(self, &guard, options, ctl).await?;
            Ok(epoch)
        }
        .await;
        guard.finish(result).await
    }
    /// Remove a retired epoch only after every manifest and orphan blob authenticates
    /// and none needs it. Corruption or an unavailable historical key stops retirement.
    pub async fn key_retire(&self, epoch: u32, ctl: &Ctl) -> Result<()> {
        let guard = self.key_guard(LockOperation::KeyRetire, ctl).await?;
        let result = async {
            let security = self.security().await?;
            let snapshot = security.sealed.as_ref().expect("encrypted");
            if epoch == snapshot.descriptor.active()
                || !snapshot.descriptor.epochs.iter().any(|e| e.epoch == epoch)
            {
                return Err(slots::config(
                    "only a registered retired epoch can be removed",
                ));
            }
            // A pending manifest can still appear after its lease disappears.
            // Its own encryption epoch need not occur in any of its blobs.
            let needs_epoch = |m: &crate::Manifest| {
                m.encryption
                    .as_ref()
                    .and_then(|e| e.get("epoch"))
                    .and_then(|e| e.as_u64())
                    == Some(epoch as u64)
            };
            for claim in crate::manifest::publication_claims(self).await? {
                ctl.check()?;
                if crate::manifest::read_claim(self, &claim.location, &security)
                    .await?
                    .as_ref()
                    .is_some_and(needs_epoch)
                {
                    return Err(slots::config("epoch is still required by a pending backup"));
                }
            }
            let manifests = self
                .scan_manifests()
                .await?
                .0
                .into_iter()
                .map(|entry| entry.manifest)
                .collect::<Result<Vec<_>>>()?;
            for manifest in &manifests {
                crate::manifest::validate_controlled(
                    manifest,
                    self.marker.piece_bytes,
                    sparkles_core::formats::READABLE_INDEX_FORMATS,
                    ctl,
                )?;
            }
            if manifests.iter().any(|m| needs_epoch(m)) {
                return Err(slots::config("epoch is still required by a backup"));
            }
            let listed = self
                .store
                .list(Some(&Key::from("blobs")))
                .try_collect::<Vec<_>>()
                .await?;
            for meta in listed {
                ctl.check()?;
                let id = layout::blob_id_of(&meta.location).ok_or_else(|| {
                    slots::config("invalid blob object name during epoch retirement")
                })?;
                let bytes = repository::read_bounded(
                    &self.store,
                    &meta.location,
                    snapshot.stored_limit(MAX_PIECE_BYTES)?,
                )
                .await?;
                if snapshot.check_orphan(&bytes, layout::content_id(id))? == epoch {
                    return Err(slots::config(
                        "epoch is still required by an orphan blob; run GC first",
                    ));
                }
            }
            let (previous, _) = marker(&self.store).await?;
            let mut next = previous.clone();
            let mut descriptor = snapshot.descriptor.clone();
            descriptor.epochs.retain(|e| e.epoch != epoch);
            descriptor.sign(snapshot.active())?;
            next.encryption = Some(serde_json::to_value(descriptor).expect("serializes"));
            let retired = repository::read_slots(&self.store)
                .await?
                .into_iter()
                .filter(|slot| slot.epoch == epoch)
                .map(|slot| slot.id)
                .collect();
            let intent = Retirement {
                previous,
                next,
                epoch,
                slots: retired,
            };
            intent.check(self.marker.id)?;
            retirement_targets(self, &intent).await?;
            ctl.check()?;
            self.store
                .put_opts(
                    &Key::from(RETIREMENT),
                    PutPayload::from(
                        serde_json::to_vec(&intent)
                            .map_err(|_| slots::config("cannot serialize retirement intent"))?,
                    ),
                    PutOptions::from(PutMode::Create),
                )
                .await?;
            ctl.check()?;
            publish(self, &guard, &intent.previous, &intent.next, ctl).await?;
            recover_retirement(self, &guard, ctl).await?;
            Ok(())
        }
        .await;
        guard.finish(result).await
    }
}

#[cfg(test)]
#[path = "manage_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "write_only_tests.rs"]
mod write_only_tests;
