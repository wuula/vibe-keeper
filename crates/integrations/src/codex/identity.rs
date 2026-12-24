//! Read-only association evidence. Destructive operations still validate full session history.
use super::{CodexAdapter, CodexError, CodexSessionDiscoveryCache, rollout_file_identity};
use serde_json::Value;
use std::{collections::HashSet, path::PathBuf};
use uuid::Uuid;
use vibe_protocol::ToolSessionId;

const MAX_IDENTITY_HEADER: u64 = 64 * 1024;

impl CodexAdapter {
    /// Reads only complete rollout headers to propose a main-session association candidate.
    ///
    /// This does not authorize an operation. Callers must independently verify the live exclusive
    /// writer, its start identity and the authenticated Host before recording an association.
    /// # Errors
    /// Rejects another Home, unsafe paths, malformed/oversized headers, internal agents and
    /// ambiguous base/continuation identities. A bad existing file is never an empty session.
    pub fn association_session_id(&self, id: &ToolSessionId) -> Result<Option<Uuid>, CodexError> {
        let native = self.native_session_id(id)?;
        let files = self.active_session_files(
            &HashSet::from([native]),
            &mut CodexSessionDiscoveryCache::default(),
        )?;
        let mut primary_seen = false;
        let mut segments = HashSet::new();
        let mut verified = None;
        for file in files {
            let identity = rollout_file_identity(&file).ok_or(CodexError::InvalidSession)?;
            match identity.segment_id {
                None if !primary_seen => primary_seen = true,
                Some(segment) if segments.insert(segment) => {}
                _ => return Err(CodexError::AmbiguousSession),
            }
            let header = crate::jsonl::identity_header(&file, MAX_IDENTITY_HEADER)
                .map_err(|_| CodexError::InvalidSession)
                .and_then(|bytes| header_identity(&bytes, native))?;
            if verified
                .as_ref()
                .is_some_and(|previous| previous != &header)
            {
                return Err(CodexError::AmbiguousSession);
            }
            verified = Some(header);
        }
        match verified {
            Some((_, false)) => Ok(Some(native)),
            Some((_, true)) => Err(CodexError::InvalidSession),
            None => Ok(None),
        }
    }
}

fn header_identity(bytes: &[u8], native: Uuid) -> Result<(PathBuf, bool), CodexError> {
    let record: Value = serde_json::from_slice(bytes).map_err(|_| CodexError::InvalidSession)?;
    let payload = &record["payload"];
    if record["type"] != "session_meta"
        || payload["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            != Some(native)
    {
        return Err(CodexError::InvalidSession);
    }
    let cwd = payload["cwd"]
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .ok_or(CodexError::InvalidSession)?;
    let source = &payload["source"];
    let subagent = source.as_str() == Some("subagent")
        || source
            .as_object()
            .is_some_and(|source| source.contains_key("subagent"));
    Ok((PathBuf::from(cwd), subagent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, io::Write};
    use tempfile::{TempDir, tempdir};

    struct Fixture {
        _directory: TempDir,
        adapter: CodexAdapter,
        native: Uuid,
        id: ToolSessionId,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempdir().unwrap();
            let home = directory.path().join("home");
            let native = Uuid::new_v4();
            let adapter = CodexAdapter::new(std::env::current_exe().unwrap(), &home).unwrap();
            fs::create_dir(home.join("sessions")).unwrap();
            let file = home
                .join("sessions")
                .join(format!("rollout-{native}.jsonl"));
            let id = ToolSessionId::parse(format!(
                "codex:{}:{native}",
                super::super::home_digest(adapter.home())
            ))
            .unwrap();
            let fixture = Self {
                _directory: directory,
                adapter,
                native,
                id,
                file,
            };
            fixture.write_header(&json!({"id": native, "cwd": "/project"}));
            fixture
        }
        fn write_header(&self, payload: &Value) {
            fs::write(
                &self.file,
                format!("{}\n", json!({"type":"session_meta", "payload":payload})),
            )
            .unwrap();
        }
    }

    #[test]
    fn association_does_not_read_history_or_treat_a_bad_header_as_empty() {
        let f = Fixture::new();
        // A sparse 64MiB body cannot affect a header-only query. It contains no valid messages.
        fs::OpenOptions::new()
            .write(true)
            .open(&f.file)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        assert_eq!(
            f.adapter.association_session_id(&f.id).unwrap(),
            Some(f.native)
        );
        fs::write(&f.file, b"broken\n").unwrap();
        assert!(f.adapter.association_session_id(&f.id).is_err());
        fs::remove_file(&f.file).unwrap();
        assert_eq!(f.adapter.association_session_id(&f.id).unwrap(), None);
    }

    #[test]
    fn association_rejects_namespace_mismatch_and_incomplete_or_oversized_headers() {
        let f = Fixture::new();
        let other = ToolSessionId::parse(format!("codex:000000000000:{}", f.native)).unwrap();
        assert!(f.adapter.association_session_id(&other).is_err());
        for payload in [
            json!({"id":Uuid::new_v4(), "cwd":"/project"}),
            json!({"id":f.native}),
            json!({"id":f.native,"cwd":""}),
        ] {
            f.write_header(&payload);
            assert!(f.adapter.association_session_id(&f.id).is_err());
        }
        f.write_header(&json!({"id":f.native,"cwd":"/project","padding":"x".repeat(usize::try_from(MAX_IDENTITY_HEADER).unwrap())}));
        assert!(f.adapter.association_session_id(&f.id).is_err());
        fs::write(&f.file, br#"{"type":"session_meta"}"#).unwrap();
        assert!(f.adapter.association_session_id(&f.id).is_err());
    }

    #[test]
    fn association_rechecks_replaced_headers_and_rejects_internal_agents() {
        let f = Fixture::new();
        for source in [json!("subagent"), json!({"subagent":"review"})] {
            assert_eq!(
                f.adapter.association_session_id(&f.id).unwrap(),
                Some(f.native)
            );
            f.write_header(&json!({"id":f.native,"cwd":"/project","source":source}));
            assert!(f.adapter.association_session_id(&f.id).is_err());
            f.write_header(&json!({"id":f.native,"cwd":"/project"}));
        }
    }

    #[test]
    fn association_preserves_segment_conflicts_and_primary_ambiguity() {
        let f = Fixture::new();
        let segment = f
            .file
            .with_file_name(format!("next-{}_{}.jsonl", f.native, Uuid::new_v4()));
        fs::copy(&f.file, &segment).unwrap();
        assert_eq!(
            f.adapter.association_session_id(&f.id).unwrap(),
            Some(f.native)
        );
        fs::write(&segment, b"incomplete continuation\n").unwrap();
        assert!(f.adapter.association_session_id(&f.id).is_err());
        fs::write(
            &segment,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":Uuid::new_v4(),"cwd":"/project"}})
            ),
        )
        .unwrap();
        assert!(f.adapter.association_session_id(&f.id).is_err());
        fs::copy(&f.file, &segment).unwrap();
        let duplicate_segment = segment.with_file_name(format!(
            "duplicate-{}",
            segment.file_name().unwrap().to_str().unwrap()
        ));
        fs::copy(&segment, &duplicate_segment).unwrap();
        assert!(matches!(
            f.adapter.association_session_id(&f.id),
            Err(CodexError::AmbiguousSession)
        ));
        fs::remove_file(duplicate_segment).unwrap();
        writeln!(
            fs::File::create(&segment).unwrap(),
            "{}",
            json!({"type":"session_meta","payload":{"id":f.native,"cwd":"/another"}})
        )
        .unwrap();
        assert!(matches!(
            f.adapter.association_session_id(&f.id),
            Err(CodexError::AmbiguousSession)
        ));
        fs::remove_file(segment).unwrap();
        fs::copy(
            &f.file,
            f.file
                .with_file_name(format!("duplicate-{}.jsonl", f.native)),
        )
        .unwrap();
        assert!(matches!(
            f.adapter.association_session_id(&f.id),
            Err(CodexError::AmbiguousSession)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn association_refuses_a_rollout_replaced_by_a_symlink() {
        let f = Fixture::new();
        let original = f.file.with_extension("original");
        fs::rename(&f.file, &original).unwrap();
        std::os::unix::fs::symlink(original, &f.file).unwrap();
        assert!(matches!(
            f.adapter.association_session_id(&f.id),
            Err(CodexError::UnsafePath)
        ));
    }
}
