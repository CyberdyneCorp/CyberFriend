use std::collections::BTreeMap;

use async_trait::async_trait;

use super::Shared;
use crate::{
    domain::identity::{ChannelRef, Channels, PersonRef, Viewer},
    ports::acl::AclResolver,
};

/// Whatever the person may read at the moment they are asked about. Fails closed, as the real one.
#[derive(Debug, Default)]
pub struct FakeAcl {
    pub visible: Shared<BTreeMap<PersonRef, Channels>>,
    pub asked: Shared<Vec<PersonRef>>,
}

impl FakeAcl {
    pub fn letting(person: &PersonRef, channels: impl IntoIterator<Item = ChannelRef>) -> Self {
        let acl = Self::default();
        acl.let_read(person, channels);
        acl
    }

    /// Replaces what `person` may read.
    pub fn let_read(&self, person: &PersonRef, channels: impl IntoIterator<Item = ChannelRef>) {
        let channels = channels.into_iter().collect();
        self.visible.lock().insert(person.clone(), channels);
    }
}

#[async_trait]
impl AclResolver for FakeAcl {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        self.asked.lock().push(person.clone());
        let visible = self.visible.lock().get(person).cloned();
        Ok(Viewer {
            person: person.clone(),
            visible_channels: visible.unwrap_or_default(),
        })
    }
}
