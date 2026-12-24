//! Bounded reader for approved local course files (#12066).
//!
//! The composition root registers sources; consumers only hold opaque handles. Every answer is
//! taken from a fresh read of the approved bytes. No text is cached or logged, nothing is
//! fetched, and no parser or tool runs.

mod source_file;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use maekon_core::models::course_evidence::{
    CourseAccessDecision, CourseByteSpan, CourseEvidenceError as Error, CourseEvidenceReference,
    CourseEvidenceRequest, CourseExcerpt, COURSE_OPERATION_TIMEOUT_MS, COURSE_READER_REVISION,
    MAX_CONCURRENT_COURSE_READS, MAX_COURSE_DOCUMENTS, MAX_COURSE_EXCERPT_BYTES,
    MAX_COURSE_QUERY_BYTES, MAX_COURSE_SEARCH_RESULTS,
};
use maekon_core::ports::course_evidence::{CourseEvidenceAccess, CourseEvidenceReader};

use source_file::{Fingerprint, SourceText};

const OPERATION_TIMEOUT: Duration = Duration::from_millis(COURSE_OPERATION_TIMEOUT_MS);

pub struct LocalCourseEvidenceReader {
    access: Arc<dyn CourseEvidenceAccess>,
    slots: Arc<Semaphore>,
    registry: RwLock<Registry>,
}

struct Registry {
    /// Replaced by every revocation, so a registration still in flight cannot outlive one.
    generation: Uuid,
    sources: HashMap<Uuid, ApprovedSource>,
}

#[derive(Clone)]
struct ApprovedSource {
    request: CourseEvidenceRequest,
    approval_id: Uuid,
    path: PathBuf,
    fingerprint: Fingerprint,
}

impl LocalCourseEvidenceReader {
    pub fn new(access: Arc<dyn CourseEvidenceAccess>) -> Self {
        Self {
            access,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_COURSE_READS)),
            registry: RwLock::new(Registry {
                generation: Uuid::new_v4(),
                sources: HashMap::new(),
            }),
        }
    }

    /// Binds a path chosen in the trusted backend to the bytes it holds now.
    /// A handle in use must be revoked before it can be bound again.
    pub async fn register(
        &self,
        request: CourseEvidenceRequest,
        path: PathBuf,
    ) -> Result<(), Error> {
        let operation = self.begin()?;
        operation
            .in_time(async {
                let generation = self.registry.read().generation;
                self.authorize(&request).await?;
                self.registry.read().admits(generation, &request)?;
                let fingerprint = operation.load(path.clone(), None).await?.fingerprint;
                self.authorize_now(&request)?;
                let mut registry = self.registry.write();
                registry.admits(generation, &request)?;
                registry.sources.insert(
                    request.source_handle,
                    ApprovedSource {
                        request,
                        approval_id: Uuid::new_v4(),
                        path,
                        fingerprint,
                    },
                );
                Ok(())
            })
            .await
    }

    /// Forgets one source. Citations of it stay invalid even if the same file is registered again.
    pub fn revoke(&self, source_handle: Uuid) {
        let mut registry = self.registry.write();
        registry.sources.remove(&source_handle);
        registry.generation = Uuid::new_v4();
    }

    pub fn clear(&self) {
        let mut registry = self.registry.write();
        registry.sources.clear();
        registry.generation = Uuid::new_v4();
    }

    /// Reads the source approved for `request` and hands out what `select` took from it, if
    /// access and approval still stand. Nothing is awaited after the read, so the last check
    /// sees every change that happened while waiting.
    async fn deliver<T>(
        &self,
        request: &CourseEvidenceRequest,
        select: impl FnOnce(&Evidence<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let operation = self.begin()?;
        operation
            .in_time(async {
                self.authorize(request).await?;
                let source = self.source(request)?;
                let text = operation
                    .load(source.path.clone(), Some(source.fingerprint))
                    .await?;
                let answer = select(&Evidence {
                    source: &source,
                    text: text.as_str()?,
                })?;
                self.authorize_now(request)?;
                if self.source(request)?.approval_id != source.approval_id {
                    return Err(Error::Stale);
                }
                Ok(answer)
            })
            .await
    }

    fn begin(&self) -> Result<Operation, Error> {
        let slot = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|_| Error::LimitExceeded)?;
        Ok(Operation {
            deadline: Instant::now() + OPERATION_TIMEOUT,
            slot: Arc::new(slot),
        })
    }

    async fn authorize(&self, request: &CourseEvidenceRequest) -> Result<(), Error> {
        request.validate()?;
        granted(request, self.access.check(request).await)
    }

    fn authorize_now(&self, request: &CourseEvidenceRequest) -> Result<(), Error> {
        granted(request, self.access.check_current(request))
    }

    fn source(&self, request: &CourseEvidenceRequest) -> Result<ApprovedSource, Error> {
        let registry = self.registry.read();
        let source = registry
            .sources
            .get(&request.source_handle)
            .ok_or(Error::AccessRevoked)?;
        if source.request != *request {
            return Err(Error::EvidenceMismatch);
        }
        Ok(source.clone())
    }
}

#[async_trait]
impl CourseEvidenceReader for LocalCourseEvidenceReader {
    async fn read(
        &self,
        request: &CourseEvidenceRequest,
        span: CourseByteSpan,
    ) -> Result<CourseExcerpt, Error> {
        self.deliver(request, |evidence| evidence.excerpt(span))
            .await
    }

    async fn search(
        &self,
        request: &CourseEvidenceRequest,
        query: &str,
    ) -> Result<Vec<CourseExcerpt>, Error> {
        if !(1..=MAX_COURSE_QUERY_BYTES).contains(&query.len()) {
            return Err(Error::LimitExceeded);
        }
        self.deliver(request, |evidence| evidence.search(query))
            .await
    }

    async fn dereference(
        &self,
        reference: &CourseEvidenceReference,
    ) -> Result<CourseExcerpt, Error> {
        self.deliver(&reference.request, |evidence| {
            let excerpt = evidence.excerpt(reference.span)?;
            if excerpt.reference != *reference {
                return Err(Error::EvidenceMismatch);
            }
            Ok(excerpt)
        })
        .await
    }
}

impl Registry {
    fn admits(&self, generation: Uuid, request: &CourseEvidenceRequest) -> Result<(), Error> {
        if self.generation != generation {
            return Err(Error::AccessRevoked);
        }
        if self.sources.contains_key(&request.source_handle) {
            return Err(Error::EvidenceMismatch);
        }
        if self.sources.len() >= MAX_COURSE_DOCUMENTS {
            return Err(Error::LimitExceeded);
        }
        Ok(())
    }
}

/// Access counts only for the epoch the request was made in.
fn granted(request: &CourseEvidenceRequest, decision: CourseAccessDecision) -> Result<(), Error> {
    match decision {
        CourseAccessDecision::Allowed { access_epoch } if access_epoch == request.access_epoch => {
            Ok(())
        }
        CourseAccessDecision::Allowed { .. } => Err(Error::AccessRevoked),
        CourseAccessDecision::Denied => Err(Error::AccessDenied),
        CourseAccessDecision::Unknown => Err(Error::AccessUnknown),
    }
}

/// One admitted operation. The slot is free again when the last clone is gone.
#[derive(Clone)]
struct Operation {
    deadline: Instant,
    slot: Arc<OwnedSemaphorePermit>,
}

impl Operation {
    async fn in_time<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        tokio::time::timeout_at(self.deadline.into(), work)
            .await
            .map_err(|_| Error::DeadlineExceeded)?
    }

    async fn load(
        &self,
        path: PathBuf,
        approved: Option<Fingerprint>,
    ) -> Result<SourceText, Error> {
        let operation = self.clone();
        tokio::task::spawn_blocking(move || {
            // A read cannot be interrupted, so it keeps the slot after its caller has given up.
            let Operation { deadline, slot } = operation;
            let result = source_file::read(&path, approved, deadline);
            drop(slot);
            result
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

/// Approved text that only leaves the reader as bounded excerpts.
struct Evidence<'a> {
    source: &'a ApprovedSource,
    text: &'a str,
}

impl Evidence<'_> {
    fn excerpt(&self, span: CourseByteSpan) -> Result<CourseExcerpt, Error> {
        let length = span
            .end
            .checked_sub(span.start)
            .ok_or(Error::EvidenceMismatch)?;
        if !(1..=MAX_COURSE_EXCERPT_BYTES).contains(&length) {
            return Err(Error::LimitExceeded);
        }
        let quote = self
            .text
            .get(span.start..span.end)
            .ok_or(Error::EvidenceMismatch)?;
        Ok(CourseExcerpt {
            reference: CourseEvidenceReference {
                request: self.source.request.clone(),
                approval_id: self.source.approval_id,
                source_sha256: self.source.fingerprint.sha256,
                reader_revision: COURSE_READER_REVISION.to_owned(),
                span,
                quote_sha256: Sha256::digest(quote).into(),
            },
            text: quote.to_owned(),
        })
    }

    /// Exact, case-sensitive, non-overlapping matches. Too many are refused, not cut off.
    fn search(&self, query: &str) -> Result<Vec<CourseExcerpt>, Error> {
        let mut excerpts = Vec::new();
        for (start, matched) in self.text.match_indices(query) {
            if excerpts.len() == MAX_COURSE_SEARCH_RESULTS {
                return Err(Error::LimitExceeded);
            }
            excerpts.push(self.excerpt(CourseByteSpan {
                start,
                end: start + matched.len(),
            })?);
        }
        Ok(excerpts)
    }
}
