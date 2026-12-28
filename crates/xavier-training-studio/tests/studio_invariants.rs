xavier_test_sandbox::isolate_test_process!();

use xavier_training_studio::{
    audit_and_sanitize_p3, compare_before_after, redact_pii_and_paths, sha256_hex,
    verify_imported_artifact, BenchmarkSnapshot, ColabBundleManifest, GpuTierProfile,
    ImportedArtifactManifest, PromotionDecision, RawTrainingSample, StudioError, TrainingJobSpec,
    TrainingTarget, REQUIRED_OAUTH_SCOPE,
};

#[test]
fn p3_audit_blocks_secrets_revoked_consent_and_redacts_paths_and_emails() {
    let raw = vec![
        RawTrainingSample {
            id: "ok-1".to_string(),
            sync_scope: "project".to_string(),
            consent_granted: true,
            consent_revoked: false,
            instruction: "Explain /home/alice/proyectosSWAL/apps/xavier auth".to_string(),
            input_context: "Owner email alice@example.com in C:\\Users\\alice\\wt\\xav".to_string(),
            output: "Uses CachedXavierToken in constant time.".to_string(),
        },
        RawTrainingSample {
            id: "secret-scope".to_string(),
            sync_scope: "secret".to_string(),
            consent_granted: true,
            consent_revoked: false,
            instruction: "Internal vault secret".to_string(),
            input_context: String::new(),
            output: "never export".to_string(),
        },
        RawTrainingSample {
            id: "secret-leak".to_string(),
            sync_scope: "project".to_string(),
            consent_granted: true,
            consent_revoked: false,
            instruction: "Config token ghp_1234567890abcdef".to_string(),
            input_context: String::new(),
            output: "leaked".to_string(),
        },
        RawTrainingSample {
            id: "revoked-1".to_string(),
            sync_scope: "public".to_string(),
            consent_granted: true,
            consent_revoked: true,
            instruction: "Revoked user data".to_string(),
            input_context: String::new(),
            output: "excluded".to_string(),
        },
    ];

    let res = audit_and_sanitize_p3(&raw).expect("one clean record survives");
    assert!(res.report.passed);
    assert_eq!(res.report.included_records, 1);
    assert_eq!(res.report.excluded_records_secret_scope, 1);
    assert_eq!(res.report.excluded_records_secret_leak, 1);
    assert_eq!(res.report.excluded_records_revoked, 1);
    assert_eq!(res.report.secrets_remaining, 0);

    let s = &res.samples[0];
    assert!(!s.instruction.contains("/home/alice"));
    assert!(!s.input_context.contains("alice@example.com"));
    assert!(!s.input_context.contains("C:\\Users\\alice"));
    assert!(s.redactions_applied >= 3);
}

#[test]
fn manifest_enforces_tos_interactive_and_minimal_oauth_scope() {
    let valid_samples = vec![RawTrainingSample {
        id: "r1".to_string(),
        sync_scope: "project".to_string(),
        consent_granted: true,
        consent_revoked: false,
        instruction: "How does FallbackChain work?".to_string(),
        input_context: String::new(),
        output: "Tries ordered adapters with circuit breaker.".to_string(),
    }];
    let p3 = audit_and_sanitize_p3(&valid_samples).unwrap();

    let mut bad_tos = TrainingJobSpec {
        run_id: "run-2026-12-14-01".to_string(),
        namespace: "app/xavier/default".to_string(),
        target: TrainingTarget::CustomEmbeddingOnnx,
        base_model: "google/embeddinggemma".to_string(),
        expert_name: "swal-embed-768".to_string(),
        gpu_profile: GpuTierProfile::AutoDetect,
        epochs: 3,
        learning_rate: 2e-5,
        lora_rank: 16,
        embedding_dim: Some(768),
        interactive_user_initiated: false, // Forbidden!
        oauth_scope: REQUIRED_OAUTH_SCOPE.to_string(),
    };
    assert!(matches!(
        ColabBundleManifest::build(bad_tos.clone(), p3.report.clone(), b"{}"),
        Err(StudioError::TosViolation { .. })
    ));

    // Broad drive scope must also be rejected
    bad_tos.interactive_user_initiated = true;
    bad_tos.oauth_scope = "https://www.googleapis.com/auth/drive".to_string();
    assert!(matches!(
        ColabBundleManifest::build(bad_tos.clone(), p3.report.clone(), b"{}"),
        Err(StudioError::TosViolation { .. })
    ));

    bad_tos.oauth_scope = REQUIRED_OAUTH_SCOPE.to_string();
    let ok = ColabBundleManifest::build(bad_tos, p3.report, b"{\"ok\":true}")
        .expect("compliant spec succeeds");
    assert_eq!(ok.drive_folder_path, "Xavier-Studio/run-2026-12-14-01");
}

#[test]
fn imported_artifact_verifier_rejects_tampering_and_wrong_dimensions() {
    let bytes = b"fake-onnx-model-binary-payload";
    let manifest = ImportedArtifactManifest {
        run_id: "run-1".to_string(),
        target: TrainingTarget::CustomEmbeddingOnnx,
        filename: "swal_embed_768.onnx".to_string(),
        sha256_hex: sha256_hex(bytes),
        byte_size: bytes.len() as u64,
        embedding_dim: Some(768),
        gpu_detected: "NVIDIA L4".to_string(),
        final_train_loss: 0.142,
    };

    assert!(verify_imported_artifact(
        &manifest,
        "run-1",
        TrainingTarget::CustomEmbeddingOnnx,
        bytes
    )
    .is_ok());

    // Tampered byte fails closed
    let mut tampered = bytes.to_vec();
    tampered[0] ^= 0xFF;
    assert!(matches!(
        verify_imported_artifact(
            &manifest,
            "run-1",
            TrainingTarget::CustomEmbeddingOnnx,
            &tampered
        ),
        Err(StudioError::ArtifactVerificationFailed { .. })
    ));

    // Wrong embedding dim (512 != 768) rejected
    let mut bad_dim = manifest.clone();
    bad_dim.embedding_dim = Some(512);
    assert!(matches!(
        verify_imported_artifact(
            &bad_dim,
            "run-1",
            TrainingTarget::CustomEmbeddingOnnx,
            bytes
        ),
        Err(StudioError::ArtifactVerificationFailed { .. })
    ));
}

#[test]
fn benchmark_delta_promotes_gains_and_blocks_regressions() {
    let base = BenchmarkSnapshot {
        recall_at_5: 0.86,
        mrr: 0.79,
        ndcg_at_10: 0.82,
        latency_p95_ms: 90.0,
    };
    let better = BenchmarkSnapshot {
        recall_at_5: 0.94,
        mrr: 0.88,
        ndcg_at_10: 0.91,
        latency_p95_ms: 110.0,
    };
    let worse = BenchmarkSnapshot {
        recall_at_5: 0.81,
        mrr: 0.74,
        ndcg_at_10: 0.78,
        latency_p95_ms: 85.0,
    };

    assert_eq!(
        compare_before_after(base, better, 200.0).decision,
        PromotionDecision::PromoteCandidate
    );
    assert_eq!(
        compare_before_after(base, worse, 200.0).decision,
        PromotionDecision::RejectRegression
    );
}

#[test]
fn p3_requires_explicit_scope_and_consent_and_drops_source_ids() {
    let (text, count) = xavier_training_studio::redact_pii_and_paths("Mail: persona@example.org.");
    assert_eq!(count, 1);
    assert!(!text.contains("example.org"));
    let mut row = RawTrainingSample {
        id: "owner@example.org".into(),
        sync_scope: "unknown".into(),
        consent_granted: true,
        consent_revoked: false,
        instruction: "instruction".into(),
        input_context: String::new(),
        output: "answer".into(),
    };
    assert!(audit_and_sanitize_p3(std::slice::from_ref(&row)).is_err());
    row.sync_scope = "project".into();
    row.consent_granted = false;
    assert!(audit_and_sanitize_p3(std::slice::from_ref(&row)).is_err());
    row.consent_granted = true;
    let clean = audit_and_sanitize_p3(&[row]).unwrap();
    assert_eq!(clean.samples[0].id, "sample-1");
}

#[test]
fn p3_redacts_any_absolute_fs_path_and_preserves_urls() {
    for path in [
        "/srv/app/secret.txt",
        "/var/lib/x",
        "/opt/tool/bin/run",
        "/etc/ssl/private.key",
        "/mnt/data/file.bin",
        "/tmp/cache/blob",
        "/home/alice/proyectosSWAL/apps/xavier/src/main.rs",
        "D:\\data\\x",
        "D:/data/x",
        "C:\\Users\\alice\\wt\\xav",
        r"\\server\share\x",
    ] {
        let (out, count) = redact_pii_and_paths(&format!("see {path} end"));
        assert_eq!(count, 1, "{path} must be redacted exactly once, got: {out}");
        assert!(
            !out.contains(path),
            "absolute path {path} leaked through redaction: {out}"
        );
        assert!(out.contains("<redacted-path>"), "got: {out}");
    }

    // URLs are not filesystem paths and must survive untouched.
    let (out, count) = redact_pii_and_paths(
        "docs https://example.com/home/guide and http://example.com/a/b?x=1 end",
    );
    assert_eq!(count, 0, "URLs must not be redacted as paths, got: {out}");
    assert!(out.contains("https://example.com/home/guide"));
    assert!(out.contains("http://example.com/a/b?x=1"));
}

#[test]
fn p3_redacts_embedded_and_quoted_paths_without_leaking_suffixes() {
    let cases: &[(&str, &[&str])] = &[
        (
            "config=/srv/private/customer.json",
            &["/srv/private/customer.json", "private/customer.json"],
        ),
        (r#""path":"/srv/x""#, &["/srv/x"]),
        ("--file=/etc/y", &["/etc/y"]),
        (
            r#""/srv/my data/x.json""#,
            &["/srv/my data", "my data", "data/x.json"],
        ),
        (
            r#"path=C:\Users\alice\secret.txt"#,
            &["C:\\Users\\alice\\secret.txt", r"Users\alice"],
        ),
        (
            r"share=\\nas\backups\db.dump",
            &[r"\\nas\backups\db.dump", "backups"],
        ),
    ];

    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "got: {out}");
        for needle in *leaked {
            assert!(
                !out.contains(needle),
                "{input} leaked suffix {needle:?} in output: {out}"
            );
        }
        assert!(
            !out.contains("=/$") && !out.contains("=/srv") && !out.contains("=/etc"),
            "path suffix survived after delimiter in: {out}"
        );
    }

    // The quoted spaced path must be gone as a whole (no trailing "x.json").
    let (out, count) = redact_pii_and_paths(r#"open "/srv/my data/x.json" now"#);
    assert!(count >= 1, "got: {out}");
    assert!(!out.contains("my data"), "spaced path leaked: {out}");
    assert!(!out.contains("x.json"), "path suffix leaked: {out}");
    assert!(out.contains("<redacted-path>"), "got: {out}");
}

#[test]
fn p3_redacts_quoted_paths_with_escaped_quotes_without_leaking_suffix() {
    let cases: &[(&str, &[&str])] = &[
        (
            r#""/home/alice/a\"b/secret.txt""#,
            &["/home/alice", "alice", "secret.txt", "b/secret"],
        ),
        (
            r"'C:\Users\bob\it\'s\x'",
            &["C:\\Users", "bob", r"it\'s", r"s\x", r"Users\bob"],
        ),
    ];
    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "{input} got: {out}");
        for needle in *leaked {
            assert!(
                !out.contains(needle),
                "{input} leaked suffix {needle:?} in output: {out}"
            );
        }
    }

    // Ambiguous trailing escaped quote / Windows trailing backslash: fail
    // closed to end of line instead of leaking the rest of the line.
    for input in [
        r#"'C:\Users\bob\it\'s\x and tail"#,
        r#""/home/alice/dir\" and tail"#,
    ] {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "{input} got: {out}");
        assert!(!out.contains("tail"), "{input} leaked tail: {out}");
        assert!(!out.contains("s\\x"), "{input} leaked suffix: {out}");
    }
}

#[test]
fn p3_ambiguous_windows_trailing_backslash_quote_fails_closed() {
    // A Windows path ending in a backslash directly before the closing quote
    // is ambiguous with an escaped quote. The span must close there and the
    // rest of the line must fail closed so no sensitive suffix survives.
    let cases: &[(&str, &[&str])] = &[
        (
            r#""C:\Users\alice\" "D:\Private Folder\confidential.txt""#,
            &[
                r"C:\Users\alice",
                "alice",
                r"D:\Private",
                "Private Folder",
                "Folder",
                "confidential.txt",
            ],
        ),
        (
            "\"C:\\Users\\alice\\\"\n\"D:\\Private Folder\\confidential.txt\"",
            &[
                r"C:\Users\alice",
                "alice",
                "Private Folder",
                "confidential.txt",
            ],
        ),
        (
            "\"C:\\Users\\alice\\\"\nsee \"D:\\Private Folder\\confidential.txt\" now",
            &[
                r"C:\Users\alice",
                "alice",
                "Private Folder",
                "confidential.txt",
            ],
        ),
        // Second token is not an absolute path but still carries a sensitive
        // suffix: fail closed on the rest of the line after the ambiguous close.
        (
            r#""C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                r"C:\Users\alice",
                "alice",
                "Private Folder",
                "Folder",
                "confidential.txt",
            ],
        ),
        (
            r#""C:\Users\alice\" "confidential.txt""#,
            &[r"C:\Users\alice", "alice", "confidential.txt"],
        ),
    ];

    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "{input} got: {out}");
        for needle in *leaked {
            assert!(
                !out.contains(needle),
                "{input} leaked {needle:?} in output: {out}"
            );
        }
    }
}

#[test]
fn p3_e2e_embedded_and_quoted_paths_do_not_survive_audit() {
    let raw = vec![RawTrainingSample {
        id: "embedded-path-leak-1".to_string(),
        sync_scope: "project".to_string(),
        consent_granted: true,
        consent_revoked: false,
        instruction: "run with config=/srv/private/customer.json now".to_string(),
        input_context: r#"{"path":"/srv/x"}"#.to_string(),
        output: r#"wrote "/srv/my data/x.json" ok"#.to_string(),
    }];

    let res = audit_and_sanitize_p3(&raw).expect("consented project record is included");
    assert!(res.report.passed);
    let s = &res.samples[0];
    for field in [&s.instruction, &s.input_context, &s.output] {
        assert!(!field.contains("/srv/private"), "leaked: {field}");
        assert!(!field.contains("/srv/x"), "leaked: {field}");
        assert!(!field.contains("/etc/y"), "leaked: {field}");
        assert!(!field.contains("my data"), "leaked: {field}");
        assert!(!field.contains("x.json"), "leaked: {field}");
        assert!(!field.contains("customer.json"), "leaked: {field}");
    }
    assert!(s.redactions_applied >= 3, "got {}", s.redactions_applied);
    assert!(res.report.total_redactions >= 3);
}

#[test]
fn p3_e2e_absolute_path_does_not_survive_sanitized_output() {
    let raw = vec![RawTrainingSample {
        id: "path-leak-1".to_string(),
        sync_scope: "project".to_string(),
        consent_granted: true,
        consent_revoked: false,
        instruction: "Debug config at /srv/app/secret.txt please".to_string(),
        input_context: "Also D:\\ops\\prod.env and \\\\nas\\backups\\db.dump".to_string(),
        output: "Done.".to_string(),
    }];

    let res = audit_and_sanitize_p3(&raw).expect("consented project record is included");
    let s = &res.samples[0];
    assert!(
        !s.instruction.contains("/srv/app/secret.txt"),
        "sanitized instruction leaked the absolute path: {}",
        s.instruction
    );
    assert!(!s.input_context.contains("D:\\ops\\prod.env"));
    assert!(!s.input_context.contains("backups"));
    assert!(s.redactions_applied >= 3, "got {}", s.redactions_applied);
    assert!(res.report.total_redactions >= 3);
}

#[test]
fn p3_redacts_home_relative_paths_and_unicode_quoted_paths() {
    for path in [
        "~/secret.txt",
        "~alice/private/key.pem",
        "path=~/config.toml",
        "path=~bob/projects/x",
    ] {
        let (out, count) = redact_pii_and_paths(&format!("see {path} end"));
        assert!(count >= 1, "{path} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "got: {out}");
        assert!(!out.contains(path), "{path} leaked in: {out}");
    }
    let (out, _) = redact_pii_and_paths("see ~alice/private/key.pem end");
    assert!(!out.contains("~alice"), "user home leaked: {out}");
    assert!(
        !out.contains("private/key"),
        "home path suffix leaked: {out}"
    );

    let (out, count) = redact_pii_and_paths("open \u{201c}/srv/private data/x.json\u{201d} now");
    assert!(
        count >= 1,
        "unicode quoted path must be redacted, got: {out}"
    );
    assert!(out.contains("<redacted-path>"), "got: {out}");
    assert!(!out.contains("/srv"), "unicode quoted path leaked: {out}");
    assert!(!out.contains("private data"), "spaced path leaked: {out}");
    assert!(!out.contains("x.json"), "path suffix leaked: {out}");
    assert!(
        out.contains('\u{201c}') && out.contains('\u{201d}'),
        "quotes lost: {out}"
    );

    let (out, count) = redact_pii_and_paths("read \u{2018}/home/alice/my docs/report.txt\u{2019}.");
    assert!(
        count >= 1,
        "curly single-quoted path must be redacted, got: {out}"
    );
    assert!(!out.contains("my docs"), "spaced path leaked: {out}");
    assert!(!out.contains("report.txt"), "path suffix leaked: {out}");

    let (out, count) = redact_pii_and_paths("see \u{ab}C:\\Users\\alice\\secret folder\\x\u{bb}");
    assert!(
        count >= 1,
        "guillemet-quoted path must be redacted, got: {out}"
    );
    assert!(!out.contains("secret folder"), "spaced path leaked: {out}");
    assert!(!out.contains("folder"), "path suffix leaked: {out}");

    let (out, count) = redact_pii_and_paths("approx a~/x value");
    assert_eq!(count, 0, "non-boundary tilde must not be redacted: {out}");
}

#[test]
fn p3_redaction_is_linear_on_adversarial_input_and_panic_free_on_utf8() {
    let adversarial = "a-".repeat(100_000);
    assert_eq!(adversarial.chars().count(), 200_000);
    let started = std::time::Instant::now();
    let (out, count) = redact_pii_and_paths(&adversarial);
    let elapsed = started.elapsed();
    assert_eq!(count, 0, "no path/email/url in adversarial input");
    assert_eq!(out, adversarial);
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "quadratic scan suspected: 200k chars took {elapsed:?}"
    );

    let alphabet: Vec<char> =
        "abcXYZ09 \t/\\~.:'\"\u{201c}\u{201d}\u{2018}\u{2019}\u{ab}\u{bb}=:@-_()[]{},;<>%$#!\n\r\u{f1}\u{e9}\u{4e2d}\u{1f600}"
            .chars()
            .collect();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..2000 {
        let len = (next() % 96) as usize;
        let mut input = String::with_capacity(len * 2);
        for _ in 0..len {
            let idx = (next() as usize) % alphabet.len();
            input.push(alphabet[idx]);
        }
        let (out, _) = redact_pii_and_paths(&input);
        let _ = out.chars().count();
    }
}

#[test]
fn p3_redacts_file_urls_and_preserves_network_urls() {
    for input in [
        "see file:///home/alice/x end",
        "open file://C:/Users/alice/secret.txt now",
        "raw FILE:///home/alice/private/data",
        "win File://C:\\Users\\alice\\secret.txt",
    ] {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "got: {out}");
        let lower = out.to_ascii_lowercase();
        assert!(!lower.contains("file://"), "file URL leaked: {out}");
        assert!(!lower.contains("alice"), "path content leaked: {out}");
        assert!(!lower.contains("users"), "path content leaked: {out}");
    }

    for url in [
        "https://example.com/home/alice",
        "http://example.com/a/b?x=1",
        "ws://example.com/chat",
        "wss://example.com/stream",
        "ftp://example.com/pub/file.txt",
        "ftps://example.com/priv/file.txt",
    ] {
        let input = format!("see {url} end");
        let (out, count) = redact_pii_and_paths(&input);
        assert_eq!(
            count, 0,
            "network URL {url} must not be redacted, got: {out}"
        );
        assert_eq!(out, input);
    }
}

#[test]
fn p3_redacts_unclosed_and_mismatched_quote_paths_fail_closed() {
    let cases: &[(&str, &[&str])] = &[
        (
            r#"open "/srv/secret rest of line"#,
            &["/srv/secret", "secret", "rest of line"],
        ),
        (
            r#"config="/srv/my data/secret.txt and tail"#,
            &["/srv/my", "my data", "secret.txt", "and tail"],
        ),
        (
            "open \u{201c}/srv/private data/x.json and tail",
            &["/srv", "private data", "x.json", "and tail"],
        ),
        (
            "open \u{201c}/srv/secret\" mismatched close and tail",
            &["/srv", "secret", "mismatched", "and tail"],
        ),
        (
            "open \u{2018}/home/alice/my docs/report.txt",
            &["/home", "alice", "my docs", "report.txt"],
        ),
        (
            "open \u{ab}C:\\Users\\alice\\secret folder\\x and tail",
            &["C:", "alice", "secret folder", "and tail"],
        ),
    ];
    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "got: {out}");
        for needle in *leaked {
            assert!(
                !out.contains(needle),
                "{input} leaked {needle:?} in output: {out}"
            );
        }
    }

    // Unclosed quote redaction stops at end of line, preserving following lines.
    let (out, count) = redact_pii_and_paths("first \"/srv/multi word/path\nsecond /etc/other tail");
    assert!(count >= 2, "got: {out}");
    assert!(out.contains("second"), "next line lost: {out}");
    assert!(!out.contains("multi word"), "spaced path leaked: {out}");
    assert!(!out.contains("word/path"), "path suffix leaked: {out}");
    assert!(!out.contains("/etc/other"), "second path leaked: {out}");
}

#[test]
fn p3_redacts_bare_tilde_tokens_and_preserves_non_boundary_tilde() {
    for input in [
        "~",
        "see ~",
        "see ~ end",
        "line1\n~\nline2",
        "see ~, end",
        "see ~; end",
        "see ~: end",
        "see ~= end",
        "see ~( end",
        "see ~) end",
        "see ~[ end",
        "see ~] end",
        "see ~{ end",
        "see ~} end",
        "see ~< end",
        "see ~> end",
        "see ~\" end",
        "see ~' end",
        "see ~\u{201d} end",
    ] {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input:?} must be redacted, got: {out:?}");
        assert!(out.contains("<redacted-path>"), "got: {out:?}");
        assert!(
            !out.contains('~'),
            "bare tilde survived for {input:?}: {out:?}"
        );
        assert!(
            out.contains("$HOME/<redacted-path>"),
            "expected home redaction for {input:?}: {out:?}"
        );
    }

    for path in [
        "~/secret.txt",
        "~user/x",
        "~/x",
        "path=~",
        "path=~bob/projects/x",
    ] {
        let (out, count) = redact_pii_and_paths(&format!("see {path} end"));
        assert!(count >= 1, "{path} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "got: {out}");
        assert!(!out.contains(path), "{path} leaked in: {out}");
    }

    let (out, count) = redact_pii_and_paths("approx a~/x value");
    assert_eq!(count, 0, "non-boundary tilde must not be redacted: {out}");
    assert_eq!(out, "approx a~/x value");
}

#[test]
fn p3_quote_matching_is_linear_on_200k_unmatched_unicode_quotes() {
    let input = "\u{201c}".repeat(200_000);
    assert_eq!(input.chars().count(), 200_000);
    let started = std::time::Instant::now();
    let (out, count) = redact_pii_and_paths(&input);
    let elapsed = started.elapsed();
    assert_eq!(count, 0, "no path/email in unmatched quotes");
    assert_eq!(out, input);
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "quadratic quote scan suspected: 200k unmatched quotes took {elapsed:?}"
    );
}

#[test]
fn p3_e2e_file_url_unclosed_quote_and_bare_tilde_do_not_survive_audit() {
    let raw = vec![
        RawTrainingSample {
            id: "p3-fail-closed-1".to_string(),
            sync_scope: "project".to_string(),
            consent_granted: true,
            consent_revoked: false,
            instruction: "Fetch file:///home/alice/secret/config.toml now".to_string(),
            input_context: "open \"/srv/my secret data/keys.txt and more".to_string(),
            output: "roughly ~ is home".to_string(),
        },
        RawTrainingSample {
            id: "p3-clean-2".to_string(),
            sync_scope: "public".to_string(),
            consent_granted: true,
            consent_revoked: false,
            instruction: "Explain circuit breaker.".to_string(),
            input_context: String::new(),
            output: "Ordered adapters.".to_string(),
        },
    ];

    let res = audit_and_sanitize_p3(&raw).expect("consented non-secret records survive");
    assert!(res.report.passed);
    assert_eq!(res.report.total_scanned, 2);
    assert_eq!(res.report.included_records, 2);
    let sum: u32 = res.samples.iter().map(|s| s.redactions_applied).sum();
    assert_eq!(res.report.total_redactions, sum);
    assert!(res.report.total_redactions >= 3);
    assert_eq!(res.report.secrets_remaining, 0);

    let s = &res.samples[0];
    for field in [&s.instruction, &s.input_context, &s.output] {
        let lower = field.to_ascii_lowercase();
        assert!(!lower.contains("file://"), "file URL leaked: {field}");
        assert!(!lower.contains("alice"), "path content leaked: {field}");
        assert!(
            !lower.contains("/srv"),
            "unclosed quote path leaked: {field}"
        );
        assert!(
            !lower.contains("secret data"),
            "spaced path leaked: {field}"
        );
        assert!(!lower.contains("keys.txt"), "path suffix leaked: {field}");
        assert!(!field.contains('~'), "bare tilde leaked: {field}");
        assert!(
            !lower.contains("and more"),
            "unclosed quote tail leaked: {field}"
        );
    }
    assert!(s.redactions_applied >= 3, "got {}", s.redactions_applied);
    assert!(s.instruction.contains("<redacted-path>"));
    assert!(s.input_context.contains("<redacted-path>"));
    assert!(s.output.contains("<redacted-path>"));
}

#[test]
fn p3_prefixed_and_whitespace_prefixed_quoted_paths_fail_closed() {
    let cases: &[(&str, &[&str])] = &[
        (
            r#""file=C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                r"C:\Users\alice",
                "alice",
                "Users",
                "Private Folder",
                "Folder",
                "confidential.txt",
            ],
        ),
        (
            r#"" file=C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                r"C:\Users\alice",
                "alice",
                "Private Folder",
                "Folder",
                "confidential.txt",
            ],
        ),
        (
            r#""file= C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                r"C:\Users\alice",
                "alice",
                "Private Folder",
                "confidential.txt",
            ],
        ),
        (
            r#"" label=/srv/secret\" "Private Folder\confidential.txt""#,
            &[
                "/srv/secret",
                "secret",
                "Private Folder",
                "confidential.txt",
            ],
        ),
    ];

    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "{input} got: {out}");
        for needle in *leaked {
            assert!(!out.contains(needle), "{input} leaked {needle:?} in: {out}");
        }
    }
}

#[test]
fn p3_later_ambiguous_close_after_escaped_quotes_fails_closed() {
    // An earlier escaped-quote ambiguous close before the path must not mask a
    // later ambiguous close after the path. The lookup starts at the first path
    // position inside the span and fails closed on the rest of the line.
    let cases: &[(&str, &[&str])] = &[
        (
            r#""note=\" file=C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                "Private Folder",
                "Folder",
                "confidential.txt",
                r"C:\Users\alice",
                "alice",
            ],
        ),
        (
            r#""note=\"a=\" file=C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                "Private Folder",
                "Folder",
                "confidential.txt",
                r"C:\Users\alice",
                "alice",
            ],
        ),
        (
            r#""note=\"a=\"b=\" file=C:\Users\alice\" "Private Folder\confidential.txt""#,
            &[
                "Private Folder",
                "Folder",
                "confidential.txt",
                r"C:\Users\alice",
                "alice",
            ],
        ),
    ];

    for (input, leaked) in cases {
        let (out, count) = redact_pii_and_paths(input);
        assert!(count >= 1, "{input} must be redacted, got: {out}");
        assert!(out.contains("<redacted-path>"), "{input} got: {out}");
        for needle in *leaked {
            assert!(!out.contains(needle), "{input} leaked {needle:?} in: {out}");
        }
    }
}
