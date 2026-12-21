//! Terraphim documents as MCP resources: `resources/list` and
//! `resources/read` through `terraphim_mcp`'s [`ResourceProvider`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use terraphim_config::ConfigState;
use terraphim_mcp::server::{ResourceError, ResourcePage, ResourceProvider, ResourceText};
use terraphim_service::TerraphimService;
use terraphim_types::{Document, Layer, NormalizedTermValue, SearchQuery};

use crate::catalogue;
use crate::resource_mapper::TerraphimResourceMapper;

/// Upper bound on documents remembered from `resources/list` pages.
const LISTED_DOCUMENTS_CAP: usize = 512;

/// Serves Terraphim documents as `terraphim://<id>` resources.
pub(crate) struct DocumentResources {
    config_state: Arc<ConfigState>,
    mapper: TerraphimResourceMapper,
    /// Documents returned by the most recent `resources/list` pages.
    ///
    /// `read` must be able to serve every URI it advertised. Haystack search
    /// results are not persistence keys, so the page documents are kept here
    /// instead of re-searching, which would re-index the corpus for every
    /// read. Bounded by [`LISTED_DOCUMENTS_CAP`].
    listed_documents: Mutex<HashMap<String, Document>>,
}

fn internal(error: impl std::fmt::Display) -> ResourceError {
    ResourceError::Internal(error.to_string())
}

impl DocumentResources {
    pub(crate) fn new(config_state: Arc<ConfigState>) -> Self {
        Self {
            config_state,
            mapper: TerraphimResourceMapper::new(),
            listed_documents: Mutex::default(),
        }
    }

    /// A Terraphim service over a fresh state of the current configuration,
    /// so roles changed through `update_config_tool` are seen.
    async fn terraphim_service(&self) -> Result<TerraphimService, ResourceError> {
        let mut config = self.config_state.config.lock().await.clone();
        let state = ConfigState::new(&mut config)
            .await
            .map_err(|e| internal(format!("Failed to create fresh ConfigState: {e}")))?;
        Ok(TerraphimService::new(state))
    }

    /// The documents to list when no catalogue is configured: the union of a
    /// few broad searches, keyed by id.
    async fn collect_resources_by_search(&self) -> Result<Vec<Document>, ResourceError> {
        let mut service = self.terraphim_service().await?;
        let mut collected: BTreeMap<String, Document> = BTreeMap::new();
        for term in ["terraphim", "graph", "service", "haystack"] {
            let query = SearchQuery {
                search_term: NormalizedTermValue::new(term.to_string()),
                search_terms: None,
                operator: None,
                limit: Some(catalogue::PAGE_SIZE),
                skip: None,
                role: None,
                layer: Layer::default(),
                include_pinned: false,
                min_quality: None,
            };
            if let Ok(documents) = service.search(&query).await {
                for document in documents {
                    collected.entry(document.id.clone()).or_insert(document);
                }
            }
        }
        Ok(collected.into_values().collect())
    }
}

#[async_trait]
impl ResourceProvider for DocumentResources {
    async fn list(&self, cursor: Option<&str>) -> Result<ResourcePage, ResourceError> {
        let offset = cursor
            .and_then(|cursor| cursor.parse::<usize>().ok())
            .unwrap_or(0);

        // Answer from the pre-built catalogue when there is one: that performs
        // no search, so `resources/list` cannot re-index the haystack.
        let documents = match catalogue::documents().await {
            Some(documents) => documents,
            None => Arc::new(self.collect_resources_by_search().await?),
        };
        let total = documents.len();
        let page: Vec<Document> = documents
            .iter()
            .skip(offset)
            .take(catalogue::PAGE_SIZE)
            .cloned()
            .collect();

        // Remember what was advertised so `read` can serve it without
        // searching.
        if let Ok(mut cache) = self.listed_documents.lock() {
            if cache.len() + page.len() > LISTED_DOCUMENTS_CAP {
                cache.clear();
            }
            for document in &page {
                cache.insert(document.id.clone(), document.clone());
            }
        }
        let next_offset = offset + page.len();
        let resources = self
            .mapper
            .documents_to_resources(&page)
            .map_err(internal)?;
        let page = ResourcePage::new(resources);
        Ok(if next_offset < total {
            page.with_next_cursor(next_offset.to_string())
        } else {
            page
        })
    }

    async fn read(&self, uri: &str) -> Result<Vec<ResourceText>, ResourceError> {
        let doc_id = self.mapper.uri_to_id(uri).map_err(internal)?;
        let mut service = self.terraphim_service().await?;
        let mut document = service
            .get_document_by_id(&doc_id)
            .await
            .map_err(|e| internal(format!("Service error: {e}")))?;

        // Catalogue ids are haystack ids, not necessarily persistence keys.
        // Fall back to the catalogue (and the file it points at), then to the
        // documents advertised by the last listing, instead of searching.
        if document.is_none() {
            document = catalogue::document_by_id(&doc_id).await;
        }
        if document.is_none() {
            document = self
                .listed_documents
                .lock()
                .ok()
                .and_then(|cache| cache.get(&doc_id).cloned());
        }
        let document = document
            .ok_or_else(|| ResourceError::NotFound(format!("Document not found: {doc_id}")))?;
        let contents = self
            .mapper
            .document_to_resource_contents(&document)
            .map_err(internal)?;
        Ok(vec![contents])
    }
}
