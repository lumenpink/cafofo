use mocambo::offload::{audit_old_files, decide, AuditAction, AuditEntry, KeepReason, LocalEntry};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn audit_entry(path: &str, age_days: i64, now: i64) -> AuditEntry {
    AuditEntry {
        entry: LocalEntry {
            path: path.to_string(),
            sha256: "hash".to_string(),
            created_at_ms: now - age_days * DAY_MS,
        },
        favorite: false,
        pending_change: false,
        server_confirmed: true,
    }
}

#[test]
fn auditoria_razoes_acoes_e_ordem() {
    let now = 500 * DAY_MS;
    let pins = vec!["Drive/Base".to_string()];
    let mut fav = audit_entry("Fotos/fav.jpg", 200, now);
    fav.favorite = true;
    let pinned = audit_entry("Drive/Base/nota.md", 300, now);
    let mut pending = audit_entry("Fotos/pendente.jpg", 150, now);
    pending.pending_change = true;
    pending.server_confirmed = false;
    let mut unconfirmed = audit_entry("Fotos/sem-confirmar.jpg", 120, now);
    unconfirmed.server_confirmed = false;
    let eligible = audit_entry("Fotos/elegivel.jpg", 100, now);
    let recent = audit_entry("Fotos/nova.jpg", 10, now);

    let items = audit_old_files(
        &[fav, pinned, pending, unconfirmed, eligible, recent],
        now,
        90,
        &pins,
    );
    // Só vencidos, do mais antigo para o mais novo.
    let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "Drive/Base/nota.md",
            "Fotos/fav.jpg",
            "Fotos/pendente.jpg",
            "Fotos/sem-confirmar.jpg",
            "Fotos/elegivel.jpg"
        ]
    );
    let by_path = |p: &str| items.iter().find(|i| i.path == p).unwrap();
    assert_eq!(
        by_path("Drive/Base/nota.md").reason,
        Some(KeepReason::PinnedFolder)
    );
    assert_eq!(by_path("Drive/Base/nota.md").age_days, 300);
    assert!(by_path("Drive/Base/nota.md")
        .actions
        .contains(&AuditAction::RemoveRestriction));
    assert_eq!(by_path("Fotos/fav.jpg").reason, Some(KeepReason::Favorite));
    assert!(by_path("Fotos/fav.jpg")
        .actions
        .contains(&AuditAction::RemoveRestriction));
    assert!(by_path("Fotos/fav.jpg")
        .actions
        .contains(&AuditAction::DeleteDirectly));
    // Pendente manda sobre não confirmado.
    assert_eq!(
        by_path("Fotos/pendente.jpg").reason,
        Some(KeepReason::PendingChange)
    );
    assert!(by_path("Fotos/pendente.jpg")
        .actions
        .contains(&AuditAction::SyncAndDelete));
    assert_eq!(
        by_path("Fotos/sem-confirmar.jpg").reason,
        Some(KeepReason::NotConfirmedOnServer)
    );
    assert!(by_path("Fotos/sem-confirmar.jpg")
        .actions
        .contains(&AuditAction::SyncAndDelete));
    // Elegível: sem razão, apagar direto é a ação.
    assert_eq!(by_path("Fotos/elegivel.jpg").reason, None);
    assert_eq!(
        by_path("Fotos/elegivel.jpg").actions,
        vec![AuditAction::DeleteDirectly]
    );
}

#[test]
fn pendente_nunca_remove_automaticamente() {
    let now = 500 * DAY_MS;
    let entry = LocalEntry {
        path: "Fotos/pendente.jpg".to_string(),
        sha256: "hash".to_string(),
        created_at_ms: now - 365 * DAY_MS,
    };
    let d = decide(&entry, now, 90, &[], true, false, true);
    assert!(!d.remove);
    assert_eq!(d.reason, Some(KeepReason::PendingChange));
}
