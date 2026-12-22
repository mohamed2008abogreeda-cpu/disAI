//! Multi-source web search with automatic failover, result trimming, and
//! long-page summarization hooks (PRD section 7.6).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SearchError {
    #[error("source '{0}' quota exhausted")]
    QuotaExhausted(String),
    #[error("source '{0}' failed: {1}")]
    ProviderFailed(String, String),
    #[error("all search sources failed")]
    AllSourcesFailed,
    #[error("internal lock error")]
    LockPoisoned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

#[async_trait]
pub trait SearchPort: Send + Sync {
    fn source_id(&self) -> &str;
    async fn search(
        &self,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, SearchError>;
}

/// Optional summarizer hook (backed by a small LLM in production) for trimming long pages.
#[async_trait]
pub trait PageSummarizer: Send + Sync {
    async fn summarize(&self, text: &str, max_chars: usize) -> Result<String, String>;
}

/// Coordinates multiple `SearchPort` providers with automatic failover and result trimming.
pub struct MultiSourceSearch {
    sources: Vec<Arc<dyn SearchPort>>,
    max_results: usize,
    max_snippet_chars: usize,
    max_page_chars: usize,
}

impl MultiSourceSearch {
    #[must_use]
    pub fn new(
        sources: Vec<Arc<dyn SearchPort>>,
        max_results: usize,
        max_snippet_chars: usize,
        max_page_chars: usize,
    ) -> Self {
        Self {
            sources,
            max_results: max_results.max(1),
            max_snippet_chars: max_snippet_chars.max(40),
            max_page_chars: max_page_chars.max(120),
        }
    }

    /// Queries configured sources in order, switching automatically on error or quota exhaustion.
    pub async fn search(&self, query: &str) -> Result<Vec<SearchResult>, SearchError> {
        for source in &self.sources {
            match source.search(query, self.max_results).await {
                Ok(items) => {
                    let trimmed = items
                        .into_iter()
                        .take(self.max_results)
                        .map(|mut item| {
                            item.snippet = trim_chars(&item.snippet, self.max_snippet_chars);
                            if item.source.is_empty() {
                                item.source = source.source_id().to_owned();
                            }
                            item
                        })
                        .collect();
                    return Ok(trimmed);
                }
                Err(SearchError::QuotaExhausted(_) | SearchError::ProviderFailed(_, _)) => {
                    continue;
                }
                Err(other) => return Err(other),
            }
        }
        Err(SearchError::AllSourcesFailed)
    }

    /// Summarizes long fetched pages using `summarizer` before entering LLM context.
    pub async fn prepare_page_context(
        &self,
        raw_page: &str,
        summarizer: Option<&dyn PageSummarizer>,
    ) -> String {
        if raw_page.chars().count() <= self.max_page_chars {
            return raw_page.to_owned();
        }
        if let Some(s) = summarizer {
            if let Ok(summary) = s.summarize(raw_page, self.max_page_chars).await {
                return trim_chars(&summary, self.max_page_chars);
            }
        }
        trim_chars(raw_page, self.max_page_chars)
    }
}

#[must_use]
fn trim_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Deterministic in-memory search source for tests.
pub struct InMemorySearchFake {
    id: String,
    results: HashMap<String, Vec<SearchResult>>,
    fail_with: Mutex<Option<SearchError>>,
}

impl InMemorySearchFake {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            results: HashMap::new(),
            fail_with: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_results(mut self, query: impl Into<String>, items: Vec<SearchResult>) -> Self {
        self.results.insert(query.into(), items);
        self
    }

    pub fn set_failure(&self, err: Option<SearchError>) -> Result<(), SearchError> {
        let mut guard = self
            .fail_with
            .lock()
            .map_err(|_| SearchError::LockPoisoned)?;
        *guard = err;
        Ok(())
    }
}

#[async_trait]
impl SearchPort for InMemorySearchFake {
    fn source_id(&self) -> &str {
        &self.id
    }

    async fn search(
        &self,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, SearchError> {
        if let Some(err) = self
            .fail_with
            .lock()
            .map_err(|_| SearchError::LockPoisoned)?
            .clone()
        {
            return Err(err);
        }
        Ok(self
            .results
            .get(query)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(max_results)
            .collect())
    }
}
