// SPDX-License-Identifier: Apache-2.0
//! Bounded physical navigation, independent of logical album membership.
use super::*;

/// A private typed path observed in direct children, at most two components
/// below an authorized music root. Never constructed from wire identifiers.
#[derive(Clone)]
pub(crate) struct PhysicalMusic {
    root: ItemRef,
    chain: Vec<ItemRef>,
}

#[derive(Clone)]
pub(crate) struct NestedAudio {
    path: Arc<PhysicalMusic>,
    item: ItemRef,
}

impl NestedAudio {
    pub(crate) fn from_child(path: &Arc<PhysicalMusic>, child: &Item) -> Option<Self> {
        let parent = path.chain.last()?;
        let item = &child.reference;
        (path.chain.len() == 2
            && parent.kind == ItemKind::MusicAlbum
            && item.kind == ItemKind::Audio
            && !item.container
            && Arc::ptr_eq(&parent.scope, &item.scope)
            && child.parent_id.as_ref() == Some(&parent.id)
            && matches!(child.media_type, None | Some(MediaType::Audio))
            && !std::iter::once(&path.root)
                .chain(&path.chain)
                .any(|ancestor| ancestor.id == item.id)
            && !["latest", "resume", "root"]
                .iter()
                .any(|id| item.id.as_str().eq_ignore_ascii_case(id)))
        .then(|| Self {
            path: path.clone(),
            item: item.clone(),
        })
    }

    pub(crate) fn root_id(&self) -> &Id {
        self.path.root_id()
    }

    pub(crate) fn item_id(&self) -> &Id {
        &self.item.id
    }

    pub(crate) fn contains_reference(&self, value: &str) -> bool {
        self.path.contains_reference(value)
    }
}

impl PhysicalMusic {
    pub(crate) fn from_root(root: &ItemRef, child: &Item) -> Option<Self> {
        if !matches!(root.kind, ItemKind::Folder | ItemKind::CollectionFolder)
            || root.search_root.as_deref() != Some(&root.id)
        {
            return None;
        }
        Self {
            root: root.clone(),
            chain: Vec::new(),
        }
        .extend(child)
    }

    pub(crate) fn extend(&self, child: &Item) -> Option<Self> {
        let parent = self.chain.last().unwrap_or(&self.root);
        let kind = match self.chain.len() {
            0 => ItemKind::Folder,
            1 => ItemKind::MusicAlbum,
            _ => return None,
        };
        if child.reference.kind != kind
            || !child.reference.container
            || child.parent_id.as_ref() != Some(&parent.id)
            || !Arc::ptr_eq(&parent.scope, &child.reference.scope)
            || self.root.id == child.reference.id
            || self.chain.iter().any(|p| p.id == child.reference.id)
        {
            return None;
        }
        let mut next = self.clone();
        next.chain.push(child.reference.clone());
        Some(next)
    }

    pub(crate) fn root_id(&self) -> &Id {
        &self.root.id
    }

    pub(crate) fn contains_reference(&self, value: &str) -> bool {
        std::iter::once(&self.root)
            .chain(&self.chain)
            .any(|item| value.contains(item.id.as_str()))
    }
}

impl Client {
    fn check_music_refs(&self, path: &PhysicalMusic) -> Result<(), Error> {
        self.check_ref(&path.root, true)?;
        for item in &path.chain {
            self.check_ref(item, true)?;
        }
        Ok(())
    }

    // Caller owns the operation permit and deadline. Validate before fetching
    // either a listing or the single target DTO.
    async fn verify_music_path(
        &self,
        path: &PhysicalMusic,
        exact_server: bool,
    ) -> Result<(), Error> {
        self.check_identity().await?;
        let mut views = self.user_route(&["Views"]);
        views
            .query_pairs_mut()
            .append_pair("IncludeExternalContent", "false");
        let views: wire::Envelope = self.get(&views, &self.token, MAX_BODY).await?;
        if usize::try_from(views.total_record_count).ok() != Some(views.items.len()) {
            return Err(Error::CatalogChanged);
        }
        wire::validate_items(&views.items, &self.server)?;
        if !views
            .items
            .iter()
            .any(|v| v.id == path.root.id && v.kind == Some(path.root.kind))
        {
            return Err(Error::Scope);
        }
        let mut previous = &path.root.id;
        for item in &path.chain {
            let mut url = self.user_route(&["Items", item.id.as_str()]);
            url.query_pairs_mut()
                .append_pair("Fields", "ParentId")
                .append_pair("EnableImages", "false")
                .append_pair("EnableUserData", "false");
            let observed: wire::Entry = self.get(&url, &self.token, MAX_BODY).await?;
            wire::validate_items(std::slice::from_ref(&observed), &self.server)?;
            if exact_server && observed.server_id.as_ref() != Some(&self.server) {
                return Err(Error::Malformed);
            }
            if observed.id != item.id
                || observed.kind != Some(item.kind)
                || observed.parent_id.as_ref() != Some(previous)
            {
                return Err(Error::Scope);
            }
            previous = &item.id;
        }
        Ok(())
    }

    pub(crate) async fn nested_audio_detail(
        &self,
        target: &NestedAudio,
    ) -> Result<AudioDisplay, Error> {
        self.check_music_refs(&target.path)?;
        self.check_ref(&target.item, false)?;
        let parent = target.path.chain.last().ok_or(Error::Scope)?;
        let _permit = self.enter()?;
        tokio::time::timeout(self.wait, async {
            self.verify_music_path(&target.path, true).await?;
            self.audio_display(&target.item.id, &parent.id).await
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }

    /// Fresh identity, whole allowed Views, one exact DTO per physical path
    /// component, then one bounded direct listing. No logical traversal or
    /// search, and no separately nested adapter admission or timeout.
    pub(crate) async fn physical_music_children(
        &self,
        path: &PhysicalMusic,
        page: PageRequest,
    ) -> Result<Page, Error> {
        self.check_music_refs(path)?;
        let parent = path.chain.last().ok_or(Error::Scope)?;
        let _permit = self.enter()?;
        tokio::time::timeout(self.wait, async {
            self.verify_music_path(path, false).await?;
            let mut url = self.user_route(&["Items"]);
            url.query_pairs_mut()
                .append_pair("ParentId", parent.id.as_str())
                .append_pair("Recursive", "false")
                .append_pair("StartIndex", &page.offset.to_string())
                .append_pair("Limit", &page.limit.to_string())
                .append_pair("Fields", "ParentId")
                .append_pair("EnableImages", "false")
                .append_pair("EnableUserData", "false")
                .append_pair("GroupItemsIntoCollections", "false")
                .append_pair("SortBy", "SortName")
                .append_pair("SortOrder", "Ascending");
            let (query_kind, expected) = if parent.kind == ItemKind::MusicAlbum {
                ("Audio", ItemKind::Audio)
            } else {
                ("MusicAlbum", ItemKind::MusicAlbum)
            };
            url.query_pairs_mut()
                .append_pair("IncludeItemTypes", query_kind);
            let result = self
                .get_with(&url, &self.token, MAX_BODY, |body| {
                    wire::Envelope::decode_page(body, page.limit as usize)
                })
                .await?;
            let end = result.end_offset(page)?;
            wire::validate_items(&result.items, &self.server)?;
            for row in &result.items {
                if row.kind != Some(expected)
                    || row.parent_id.as_ref() != Some(&parent.id)
                    || row.id == path.root.id
                    || path.chain.iter().any(|p| p.id == row.id)
                {
                    return Err(Error::Scope);
                }
                // This query constrains physical ParentId, not logical AlbumId.
                // AlbumId may be absent or name a different logical grouping;
                // it is neither authority nor a requirement for physical scope.
                if expected == ItemKind::Audio
                    && !matches!(row.media_type, None | Some(MediaType::Audio))
                {
                    return Err(Error::Malformed);
                }
            }
            let extra = end < result.total_record_count;
            Ok(Page {
                items: result
                    .items
                    .into_iter()
                    .map(|row| row.project(&self.scope))
                    .collect(),
                reported_total: result.total_record_count,
                next_offset: (extra && end <= MAX_OFFSET).then_some(end),
                navigation_limited: extra && end > MAX_OFFSET,
            })
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }
}
