use infinidysk_core::{BlobId, ItemId, ItemKind, JobId};
use infinidysk_db::{
    ArrOwner, CheckVerdict, Db, Defect, Error, FileQuery, FileSort, Finish, FirstCheck, Handoff,
    HealthCheck, HealthFilter, HealthResult, HealthState, HealthStatus, HistoryEntry, HistoryQuery,
    Item, JobStatus, ListingChange, MediaProbe, OwnedFile, ProbeAttempt, ProbeOutcome, QueueEntry,
    Recheck, Repair, SubtreeStats,
};

/// Exercises the tree, blob and config paths that must behave the same on both backends.
async fn exercise(db: &Db) {
    // Unreferenced NZBs go at once until the retention section at the end.
    db.set_nzb_retention_days(0);
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    assert_eq!(content.id, ItemId::CONTENT);
    assert_eq!(
        db.item(ItemId::ROOT).await.expect("query").map(|i| i.path),
        Some("/".into())
    );

    let mut dir = Item::child(&content, "job", ItemKind::Directory).expect("valid");
    let nzb = BlobId::new();
    dir.nzb_blob = Some(nzb);
    let mut file = Item::child(&dir, "b.mkv", ItemKind::NzbFile).expect("valid");
    let meta = BlobId::new();
    file.meta_blob = Some(meta);
    file.nzb_blob = Some(nzb);
    file.size = Some(5 << 32);
    let mut other = Item::child(&dir, "a.mkv", ItemKind::Multipart).expect("valid");
    other.encrypted = true;
    db.insert(
        &[dir.clone(), file.clone(), other.clone()],
        &[(nzb, b"nzb"), (meta, b"meta")],
    )
    .await
    .expect("insert");

    assert_eq!(file.path, "/content/job/b.mkv");
    assert_eq!(
        db.item_by_path(&file.path).await.expect("query"),
        Some(file.clone())
    );
    let names: Vec<_> = db
        .children(dir.id)
        .await
        .expect("query")
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["a.mkv", "b.mkv"]);
    let mut names = db
        .taken_child_names(
            dir.id,
            &["A.MKV".to_owned(), "b.mkv".to_owned(), "c.mkv".to_owned()],
        )
        .await
        .expect("query");
    names.sort();
    assert_eq!(
        names,
        ["a.mkv", "b.mkv"],
        "candidates match case-insensitively"
    );
    assert!(db.has_child_named(dir.id, "A.MKV").await.expect("query"));
    assert!(!db.has_child_named(dir.id, "c.mkv").await.expect("query"));
    let ids = |items: Vec<Item>| items.into_iter().map(|i| i.id).collect::<Vec<_>>();
    assert_eq!(
        ids(db.files_in_id_range(dir.id, None).await.expect("query")),
        [file.id, other.id],
        "directories are skipped"
    );
    assert_eq!(
        ids(db
            .files_in_id_range(file.id, Some(other.id))
            .await
            .expect("query")),
        [file.id]
    );
    assert_eq!(
        db.blob(meta).await.expect("query").as_deref(),
        Some(&b"meta"[..])
    );
    db.update_blob(meta, b"meta2").await.expect("update");
    assert_eq!(
        db.blob(meta).await.expect("query").as_deref(),
        Some(&b"meta2"[..])
    );
    let (generation, _) = db
        .blob_with_generation(meta)
        .await
        .expect("query")
        .expect("stored");
    let epoch = db.blob_epoch();
    assert!(
        !db.update_blob_if(meta, generation - 1, b"stale")
            .await
            .expect("update"),
        "a write read before a newer one is refused"
    );
    assert_eq!(
        db.blob(meta).await.expect("query").as_deref(),
        Some(&b"meta2"[..])
    );
    assert_eq!(db.blob_epoch(), epoch, "a refused write changes nothing");
    assert!(
        db.update_blob_if(meta, generation, b"meta3")
            .await
            .expect("update")
    );
    assert_eq!(
        db.blob(meta).await.expect("query").as_deref(),
        Some(&b"meta3"[..])
    );
    assert_eq!(
        db.blob_epoch(),
        epoch + 1,
        "one write advances the epoch once"
    );

    let dup = Item {
        id: ItemId::new(),
        ..other.clone()
    };
    assert!(db.insert(&[dup], &[]).await.is_err(), "paths are unique");
    assert!(matches!(
        Item::child(&dir, "x/y", ItemKind::NzbFile),
        Err(Error::InvalidName(_))
    ));

    db.record_health_check(&HealthCheck {
        created_at: 7,
        item_id: file.id,
        path: file.path.clone(),
        result: HealthResult::Missing,
        repair: Repair::ActionNeeded,
        message: Some("gone".into()),
    })
    .await
    .expect("record");
    let names = |q: FileQuery<'static>| async move {
        let (rows, total) = db.files(&q).await.expect("query");
        let names: Vec<String> = rows.into_iter().map(|r| r.item.name).collect();
        (names, total)
    };
    let page = |offset| FileQuery {
        limit: 10,
        offset,
        ..FileQuery::default()
    };
    assert_eq!(
        names(page(0)).await,
        (vec!["job".into(), "a.mkv".into(), "b.mkv".into()], 3),
        "directories first"
    );
    assert_eq!(
        names(FileQuery {
            limit: 1,
            ..page(1)
        })
        .await
        .0,
        ["a.mkv"]
    );
    let flat = FileQuery {
        files_only: true,
        sort: FileSort::Size,
        descending: true,
        ..page(0)
    };
    assert_eq!(names(flat.clone()).await.0, ["b.mkv", "a.mkv"]);
    for (q, want) in [
        (
            FileQuery {
                search: Some("B.M"),
                ..flat.clone()
            },
            "b.mkv",
        ),
        (
            FileQuery {
                kind: Some(ItemKind::Multipart),
                ..flat.clone()
            },
            "a.mkv",
        ),
        (
            FileQuery {
                min_size: Some(1),
                ..flat.clone()
            },
            "b.mkv",
        ),
        (
            FileQuery {
                result: Some(HealthResult::Missing),
                ..flat.clone()
            },
            "b.mkv",
        ),
        (
            FileQuery {
                state: Some(HealthState::Unchecked),
                min_size: Some(1),
                ..flat.clone()
            },
            "b.mkv",
        ),
        (
            FileQuery {
                repair: Some(Repair::ActionNeeded),
                ..flat.clone()
            },
            "b.mkv",
        ),
        (
            FileQuery {
                encrypted: Some(true),
                ..flat.clone()
            },
            "a.mkv",
        ),
        (
            FileQuery {
                encrypted: Some(false),
                ..flat.clone()
            },
            "b.mkv",
        ),
    ] {
        assert_eq!(names(q.clone()).await.0, [want], "{q:?}");
    }
    assert_eq!(
        names(FileQuery {
            search: Some("%"),
            ..flat.clone()
        })
        .await
        .1,
        0
    );
    assert_eq!(
        names(FileQuery {
            category: Some("job"),
            ..flat.clone()
        })
        .await
        .1,
        2
    );
    assert_eq!(
        names(FileQuery {
            category: Some("jo"),
            ..flat.clone()
        })
        .await
        .1,
        0
    );
    let (rows, _) = db
        .files(&FileQuery {
            search: Some("b.mkv"),
            ..flat
        })
        .await
        .expect("query");
    assert_eq!(
        rows[0].health.as_ref().map(|h| h.repair),
        Some(Repair::ActionNeeded)
    );
    assert_eq!(db.item_checks(file.id, 5).await.expect("query").len(), 1);

    // Health work: unchecked first, recheck reasons survive a concurrent write, hidden
    // items leave listings.
    let due = |routine| async move {
        let work = db.due_health_work(100, routine, 10).await.expect("query");
        work.into_iter().map(|(i, _)| i.id).collect::<Vec<_>>()
    };
    assert_eq!(due(true).await, [file.id], "only files with metadata");
    assert_eq!(due(false).await, [] as [ItemId; 0], "routine checks off");
    let delayed = HealthStatus {
        state: HealthState::Degraded,
        next_check: Some(101),
        ..HealthStatus::default()
    };
    db.set_health_recheck(file.id, &delayed, Recheck::None, Recheck::Deferred)
        .await
        .expect("schedule deferred repair");
    assert_eq!(due(false).await, [] as [ItemId; 0]);
    assert_eq!(
        db.due_health_work(101, false, 10)
            .await
            .expect("due repair")[0]
            .0
            .id,
        file.id
    );
    let suspect = HealthStatus {
        state: HealthState::Suspect,
        next_check: Some(100),
        ..HealthStatus::default()
    };
    db.set_health_recheck(file.id, &suspect, Recheck::Deferred, Recheck::None)
        .await
        .expect("first miss");
    assert_eq!(
        due(false).await,
        [file.id],
        "a confirming re-check runs with routine off"
    );
    db.set_health_recheck(file.id, &delayed, Recheck::None, Recheck::Deferred)
        .await
        .expect("restore deferred repair");
    db.request_recheck(file.id, Recheck::Playback)
        .await
        .expect("recheck");
    db.request_recheck(file.id, Recheck::User)
        .await
        .expect("recheck");
    let (_, status) = db.health(file.id).await.expect("query").expect("exists");
    assert_eq!(status.recheck, Recheck::Playback, "the urgent reason wins");
    assert_eq!(due(false).await, [file.id], "rechecks run with routine off");
    let hidden = HealthStatus {
        state: HealthState::Hidden,
        next_check: Some(1_000),
        hidden_until: Some(2_000),
        ..status
    };
    db.set_health(file.id, &hidden, Recheck::User)
        .await
        .expect("set");
    let (item, stored) = db.health(file.id).await.expect("query").expect("exists");
    assert_eq!(item.health_state, HealthState::Hidden);
    assert_eq!(stored.recheck, Recheck::Playback, "not the handled reason");
    assert_eq!(
        due(true).await,
        [] as [ItemId; 0],
        "hidden waits for its time"
    );
    assert_eq!(
        names(flat.clone()).await.0,
        ["a.mkv"],
        "hidden files are not listed"
    );
    assert_eq!(
        names(FileQuery {
            state: Some(HealthState::Hidden),
            ..flat.clone()
        })
        .await
        .0,
        ["b.mkv"]
    );
    assert_eq!(
        db.health_summary().await.expect("query"),
        [(HealthState::Hidden, 1)]
    );

    db.reject_release("rel", &["a@b", "c@d"], 0, 50)
        .await
        .expect("reject");
    media_probes(db, &other, &file).await;
    assert!(db.is_rejected("rel", &[], 10).await.expect("query"));
    assert!(db.is_rejected("other", &["c@d"], 10).await.expect("query"));
    let listed = db.rejected_releases(10).await.expect("query");
    assert_eq!(
        listed
            .iter()
            .map(|r| (r.name.as_str(), r.expires_at))
            .collect::<Vec<_>>(),
        [("rel", 50)]
    );
    assert!(listed[0].rejected_at > 0, "stamped from the id");
    // Rejected again, the release is remembered once: more ids, and a later expiry only.
    db.reject_release("rel", &["e@f"], 10, 40)
        .await
        .expect("reject");
    db.reject_release("rel", &["a@b", "e@f"], 10, 50)
        .await
        .expect("reject");
    assert!(db.is_rejected("other", &["e@f"], 10).await.expect("query"));
    assert_eq!(db.rejected_releases(10).await.expect("query"), listed);
    assert_eq!(db.rejected_releases(50).await.expect("query"), []);
    assert!(
        !db.is_rejected("rel", &["a@b"], 50).await.expect("query"),
        "expired"
    );
    // Rejected again after it expired, the name is a new rejection: the ids of the
    // expired one stay expired.
    db.reject_release("rel", &["g@h"], 50, 90)
        .await
        .expect("reject");
    assert!(db.is_rejected("other", &["g@h"], 60).await.expect("query"));
    assert!(
        !db.is_rejected("other", &["a@b"], 60).await.expect("query"),
        "an expired id is not rejected again"
    );
    db.prune_rejected_releases(90).await.expect("prune");
    assert!(!db.is_rejected("other", &["c@d"], 0).await.expect("query"));
    assert_eq!(
        db.subtree_stats(dir.id).await.expect("query"),
        SubtreeStats {
            files: 2,
            directories: 1,
            bytes: 5 << 32
        }
    );

    db.delete_item(dir.id).await.expect("delete");
    assert_eq!(
        db.item(file.id).await.expect("query"),
        None,
        "subtree cascades"
    );
    assert_eq!(
        db.blob(meta).await.expect("query"),
        None,
        "unused blobs go too"
    );
    assert_eq!(db.blob(nzb).await.expect("query"), None);
    assert_eq!(
        db.media_probe(other.id).await.expect("query"),
        MediaProbe::default(),
        "probe rows cascade"
    );

    db.write_config(&[("sab", "{}"), ("providers", "[1]")], &[])
        .await
        .expect("write");
    db.write_config(&[("providers", "[2]")], &["sab"])
        .await
        .expect("write");
    assert_eq!(
        db.config().await.expect("query"),
        [("providers".into(), "[2]".into())]
    );

    let job = QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "job.nzb".into(),
        job_name: "job".into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 3,
        nzb_blob: BlobId::new(),
        nzb_size: 3,
        total_bytes: 5 << 32,
        paused: true,
        retry_at: Some(10),
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&job, b"nzb").await.expect("enqueue");
    assert_eq!(
        db.unhashed_jobs().await.expect("query"),
        [(job.id, job.nzb_blob)]
    );
    db.set_content_hash(job.id, "ab").await.expect("hash");
    assert_eq!(db.unhashed_jobs().await.expect("query"), []);
    assert_eq!(
        db.job_with_content("ab").await.expect("query"),
        Some(job.id)
    );
    assert_eq!(db.job_with_content("cd").await.expect("query"), None);
    let job = QueueEntry {
        content_hash: Some("ab".into()),
        ..job
    };
    assert_eq!(db.next_jobs(10, 1).await.expect("query"), [], "paused");
    assert_eq!(db.pause_jobs(&[job.id], false).await.expect("resume"), 1);
    assert_eq!(db.next_jobs(9, 1).await.expect("query"), [], "waiting");
    db.retry_job(job.id, 10, "down").await.expect("retry");
    let job = QueueEntry {
        paused: false,
        attempts: 1,
        last_error: Some("down".into()),
        ..job
    };
    assert_eq!(
        db.next_jobs(10, 1).await.expect("query"),
        std::slice::from_ref(&job)
    );
    let mut out = Item::child(&content, "job", ItemKind::Directory).expect("valid");
    out.nzb_blob = Some(job.nzb_blob);
    let history = HistoryEntry {
        id: job.id,
        created_at: 2,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: job.total_bytes,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(out.id),
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: None,
    };
    let handoff = Handoff {
        path: "/strm/tv/job/a.strm".into(),
        item: out.id,
        job: Some(job.id),
        size: None,
    };
    assert!(
        db.finish_job(
            &history,
            &[out.clone()],
            &[],
            &[],
            std::slice::from_ref(&handoff)
        )
        .await
        .expect("finish")
    );
    assert!(
        !db.finish_job(&history, &[], &[], &[], &[])
            .await
            .expect("finish"),
        "a job no longer queued is not finished twice"
    );
    assert_eq!(
        db.handoff_item(&handoff.path).await.expect("query"),
        Some(out.id)
    );
    let gone = [
        Handoff {
            path: "/strm/tv/gone/a.strm".into(),
            job: Some(JobId::new()),
            ..handoff.clone()
        },
        Handoff {
            path: "/strm/tv/old/a.srt".into(),
            item: ItemId::new(),
            job: None,
            size: Some(7),
        },
    ];
    db.record_handoffs(&gone).await.expect("record");
    let mut stale = db.stale_handoffs().await.expect("query");
    stale.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        stale,
        [gone[0].clone(), gone[1].clone()],
        "job or item gone"
    );
    db.forget_handoffs(&[gone[0].path.clone(), gone[1].path.clone()])
        .await
        .expect("forget");
    assert_eq!(db.stale_handoffs().await.expect("query"), []);
    let category = job.category.to_lowercase();
    let pending = db.pending_refreshes().await.expect("query");
    assert_eq!(pending, [(category.clone(), 1)]);
    let gone = JobId::new();
    db.add_history(
        &HistoryEntry {
            id: gone,
            download_dir: None,
            ..history.clone()
        },
        &[],
        &[],
    )
    .await
    .expect("history");
    db.refreshed(&category, 1).await.expect("refreshed");
    assert_eq!(
        db.pending_refreshes().await.expect("query"),
        [(category.clone(), 2)],
        "a finish after the read stays pending"
    );
    db.refreshed(&category, 2).await.expect("refreshed");
    assert_eq!(db.pending_refreshes().await.expect("query"), []);

    // Search limit: per media, all or nothing for a pack, sliding window, per instance.
    let arr = uuid::Uuid::now_v7();
    let reserve = |ids: &'static [i64], at: i64| db.reserve_searches(arr, "episode", ids, at);
    for at in [0, 1, 2] {
        assert!(reserve(&[1], at).await.expect("reserve"));
    }
    assert!(
        !reserve(&[2, 1], 3).await.expect("reserve"),
        "episode 1 is at the limit"
    );
    assert!(
        reserve(&[2], 3).await.expect("reserve"),
        "the denied pack reserved nothing"
    );
    assert!(
        db.reserve_searches(uuid::Uuid::now_v7(), "episode", &[1], 3)
            .await
            .expect("reserve")
    );
    assert!(
        reserve(&[1], infinidysk_db::SEARCH_WINDOW_MS)
            .await
            .expect("reserve")
    );
    replacement_cap(db, arr).await;
    replacement_charges(db).await;
    repair_requests(db).await;
    replacement_links(db).await;
    takeovers_and_late_records(db).await;
    assert_eq!(db.queue().await.expect("query"), []);
    assert_eq!(
        db.history_entry(job.id).await.expect("query"),
        Some(history.clone())
    );
    assert_eq!(
        db.completed_dirs(ItemId::CONTENT).await.expect("query"),
        [out.clone()]
    );
    assert!(db.is_completed_dir(out.id).await.expect("query"));
    assert!(!db.is_completed_dir(content.id).await.expect("query"));

    // History filters run in SQL; a completed job without its folder reports as failed.
    let mut both = vec![job.id, gone];
    both.sort_by_key(|id| id.0);
    let all = HistoryQuery::default();
    assert_eq!(history_ids(db, all).await, (both.clone(), 2));
    let completed = HistoryQuery {
        status: Some(JobStatus::Completed),
        ..all
    };
    assert_eq!(history_ids(db, completed).await, (vec![job.id], 1));
    let failed = HistoryQuery {
        status: Some(JobStatus::Failed),
        search: Some("JOB.N"),
        category: Some("tv"),
        ..all
    };
    assert_eq!(history_ids(db, failed).await, (vec![gone], 1));
    // The cutoff drops stored failures only; a missing folder cannot be retried.
    let stored_failure = JobId::new();
    db.add_history(
        &HistoryEntry {
            id: stored_failure,
            status: JobStatus::Failed,
            download_dir: None,
            ..history.clone()
        },
        &[],
        &[],
    )
    .await
    .expect("history");
    let recent = HistoryQuery {
        failed_since: Some(i64::MAX),
        ..all
    };
    assert_eq!(history_ids(db, recent).await, (both.clone(), 2));
    let recent_ids = HistoryQuery {
        ids: Some(&[stored_failure, gone]),
        ..recent
    };
    assert_eq!(history_ids(db, recent_ids).await, (vec![gone], 1));
    let recent_failed = HistoryQuery {
        status: Some(JobStatus::Failed),
        ..recent
    };
    assert_eq!(history_ids(db, recent_failed).await, (vec![gone], 1));
    let recent_failed_ids = HistoryQuery {
        ids: Some(&[stored_failure, gone]),
        ..recent_failed
    };
    assert_eq!(history_ids(db, recent_failed_ids).await, (vec![gone], 1));
    let old = HistoryQuery {
        failed_since: Some(i64::MIN),
        ..all
    };
    assert_eq!(history_ids(db, old).await.1, 3);
    let at_cutoff = HistoryQuery {
        failed_since: Some(history.created_at),
        ..all
    };
    let (rows, total) = history_ids(db, at_cutoff).await;
    assert_eq!(total, 3);
    assert!(rows.contains(&stored_failure));
    let at_cutoff_ids = HistoryQuery {
        ids: Some(&[stored_failure]),
        ..at_cutoff
    };
    assert_eq!(
        history_ids(db, at_cutoff_ids).await,
        (vec![stored_failure], 1)
    );
    assert_eq!(
        db.delete_history(&[stored_failure]).await.expect("delete"),
        1
    );
    let by_id = HistoryQuery {
        ids: Some(&[gone, JobId::new(), job.id]),
        offset: 1,
        limit: Some(5),
        ..all
    };
    assert_eq!(history_ids(db, by_id).await, (vec![both[1]], 2), "paged");
    let escaped = HistoryQuery {
        search: Some("j%"),
        ..all
    };
    let other = HistoryQuery {
        category: Some("TV"),
        ..all
    };
    for q in [escaped, other] {
        assert_eq!(history_ids(db, q).await, (vec![], 0));
    }
    assert_eq!(db.history_ids(true).await.expect("query"), []);
    assert_eq!(db.history_ids(false).await.expect("query").len(), 2);

    assert_eq!(db.delete_history(&[job.id]).await.expect("delete"), 1);
    assert_eq!(
        db.job_at(&out.path).await.expect("query"),
        Some((job.id, job.job_name.clone())),
        "provenance outlives history"
    );
    assert_eq!(db.job_at(&content.path).await.expect("query"), None);

    // Arr owners: an item is free once its last owner forgets it.
    assert_eq!(
        db.job_dir(job.id).await.expect("query"),
        Some(out.path.clone())
    );
    let sub = Item::child(&out, "S", ItemKind::Directory).expect("valid");
    let ep = Item::child(&sub, "e.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[sub.clone(), ep.clone()], &[])
        .await
        .expect("insert");
    let (a, b) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    db.record_owner(a, ep.id, Some(7), "/tv/S/e.mkv", Some(job.id))
        .await
        .expect("record");
    db.record_owner(b, ep.id, None, "/tv2/S/e.mkv", None)
        .await
        .expect("record");
    db.rename_owner(a, &OwnedFile::Id(7), "/tv/S/f.mkv")
        .await
        .expect("rename");
    let forget = |arr, which| async move { db.forget_owners(arr, &which).await.expect("forget") };
    assert_eq!(forget(a, OwnedFile::Path("/tv/S/e.mkv".into())).await, []);
    let mut owners = db.owner_instances(ep.id).await.expect("query");
    owners.sort_unstable();
    assert_eq!(owners, [a.min(b), a.max(b)], "renamed, not forgotten");
    assert_eq!(
        forget(a, OwnedFile::Under("/tv/S".into())).await,
        [],
        "b still owns it"
    );
    assert_eq!(forget(b, OwnedFile::Under("/tv".into())).await, []);
    assert_eq!(forget(b, OwnedFile::Under("/tv2/".into())).await, [ep.id]);
    db.record_owner(a, ep.id, Some(9), "/tv/x.mkv", None)
        .await
        .expect("record");
    let owner = ArrOwner {
        item: ep.id,
        file_id: Some(9),
        path: "/tv/x.mkv".into(),
    };
    assert_eq!(
        db.owners(a).await.expect("query"),
        std::slice::from_ref(&owner)
    );
    let stale = ArrOwner {
        path: "/tv/old.mkv".into(),
        ..owner.clone()
    };
    assert_eq!(
        db.forget_owner(a, &stale).await.expect("forget"),
        None,
        "changed since read"
    );
    db.refile_owner(a, &owner, 10).await.expect("refile");
    let owner = ArrOwner {
        file_id: Some(10),
        ..owner
    };
    assert_eq!(
        db.owners(a).await.expect("query"),
        std::slice::from_ref(&owner)
    );
    assert_eq!(
        db.forget_owner(a, &owner).await.expect("forget"),
        Some(ep.id)
    );

    // Cleanup deletes an item only while no Arr owns it.
    let re = Item::child(&sub, "f.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(std::slice::from_ref(&re), &[])
        .await
        .expect("insert");
    let owner = ArrOwner {
        item: re.id,
        file_id: Some(11),
        path: "/tv/f.mkv".into(),
    };
    db.record_owner(a, re.id, owner.file_id, &owner.path, None)
        .await
        .expect("record");
    assert_eq!(
        db.forget_owner(a, &owner).await.expect("forget"),
        Some(re.id)
    );
    let owner = ArrOwner {
        item: re.id,
        file_id: None,
        path: "/tv2/f.mkv".into(),
    };
    db.record_owner(b, re.id, owner.file_id, &owner.path, None)
        .await
        .expect("record");
    assert!(
        !db.delete_unowned(re.id).await.expect("delete"),
        "b adopted it"
    );
    assert!(db.item(re.id).await.expect("query").is_some());
    assert_eq!(db.owner_instances(re.id).await.expect("query"), [b]);
    assert_eq!(
        db.forget_owner(b, &owner).await.expect("forget"),
        Some(re.id)
    );
    assert!(db.delete_unowned(re.id).await.expect("delete"));
    assert_eq!(db.item(re.id).await.expect("query"), None);
    assert!(
        !db.delete_unowned(ItemId::new()).await.expect("delete"),
        "no such item"
    );

    // A removal confirmed for one file count goes only while the folder holds that many.
    let held = Item::child(&content, "held", ItemKind::Directory).expect("valid");
    let inner = Item::child(&held, "d", ItemKind::Directory).expect("valid");
    let one = Item::child(&inner, "1.mkv", ItemKind::NzbFile).expect("valid");
    let two = Item::child(&held, "2.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[held.clone(), inner, one, two], &[])
        .await
        .expect("insert");
    assert!(
        !db.delete_item_holding(held.id, 1).await.expect("delete"),
        "it holds two files"
    );
    assert!(db.item(held.id).await.expect("query").is_some());
    assert!(db.delete_item_holding(held.id, 2).await.expect("delete"));
    assert_eq!(db.item(held.id).await.expect("query"), None);

    db.push_arr_event(a, b"1").await.expect("push");
    db.push_arr_event(b, b"2").await.expect("push");
    let (id, arr, body) = db.next_arr_event().await.expect("query").expect("stored");
    assert_eq!((arr, body.as_slice()), (a, &b"1"[..]));
    db.drop_arr_event(id).await.expect("drop");
    let (id, _, _) = db.next_arr_event().await.expect("query").expect("stored");
    db.drop_arr_event(id).await.expect("drop");
    assert_eq!(db.next_arr_event().await.expect("query"), None);

    let job = QueueEntry {
        id: JobId::new(),
        nzb_blob: BlobId::new(),
        ..job
    };
    db.enqueue(&job, b"nzb").await.expect("enqueue");
    assert!(db.remove_job(job.id).await.expect("remove"));
    assert!(!db.remove_job(job.id).await.expect("remove"));
    assert_eq!(db.blob(job.nzb_blob).await.expect("query"), None);

    // NZB retention: kept through the window, reused by identical content, then expired.
    db.set_nzb_retention_days(1);
    let job = QueueEntry {
        id: JobId::new(),
        nzb_blob: BlobId::new(),
        content_hash: Some("ef".into()),
        ..job
    };
    db.enqueue(&job, b"nzb").await.expect("enqueue");
    assert_eq!(
        db.nzbs_with_content("ef").await.expect("query"),
        [job.nzb_blob]
    );
    assert!(db.remove_job(job.id).await.expect("remove"));
    assert_eq!(db.delete_expired_nzbs().await.expect("expire"), 0);
    let again = QueueEntry {
        id: JobId::new(),
        ..job.clone()
    };
    db.enqueue(&again, b"unused").await.expect("reuse");
    assert_eq!(
        db.blob(job.nzb_blob).await.expect("query").as_deref(),
        Some(&b"nzb"[..]),
        "the kept NZB is reused"
    );
    db.set_nzb_retention_days(0);
    assert_eq!(
        db.delete_expired_nzbs().await.expect("expire"),
        0,
        "referenced again"
    );
    db.set_nzb_retention_days(1);
    assert!(db.remove_job(again.id).await.expect("remove"));
    db.set_nzb_retention_days(0);
    assert_eq!(db.delete_expired_nzbs().await.expect("expire"), 1);
    assert_eq!(db.blob(job.nzb_blob).await.expect("query"), None);

    assert_eq!(db.prune_history(3).await.expect("prune"), 1);
    assert_eq!(db.prune_history(3).await.expect("prune"), 0);
    assert!(
        db.item(out.id).await.expect("query").is_some(),
        "pruning keeps downloads"
    );
    db.delete_item(ep.id).await.expect("delete");
    assert_eq!(
        db.item(out.id).await.expect("query"),
        None,
        "an emptied job folder goes"
    );
    assert!(db.item(content.id).await.expect("query").is_some());
    unlinked(db).await;
    unread(db).await;
    first_checks(db).await;
    listing_changes_follow_committed_writes(db).await;
}

/// Listing changes go out after their commit, and only for writes that changed
/// something.
async fn listing_changes_follow_committed_writes(db: &Db) {
    use tokio::sync::broadcast::error::TryRecvError;

    let mut listings = db.subscribe_listings();
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let job = QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "listing.nzb".into(),
        job_name: "listing job".into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 3,
        nzb_blob: BlobId::new(),
        nzb_size: 3,
        total_bytes: 1,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&job, b"nzb").await.expect("enqueue");
    assert!(matches!(listings.try_recv(), Ok(ListingChange::Nzbs)));
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));

    let mut dir = Item::child(&content, "listing job", ItemKind::Directory).expect("valid");
    dir.nzb_blob = Some(job.nzb_blob);
    let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
    let meta = BlobId::new();
    file.meta_blob = Some(meta);
    file.nzb_blob = Some(job.nzb_blob);
    file.size = Some(1);
    let history = HistoryEntry {
        id: job.id,
        created_at: 2,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: job.total_bytes,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: None,
    };
    assert!(
        db.finish_job(
            &history,
            &[dir.clone(), file.clone()],
            &[(meta, b"meta")],
            &[],
            &[]
        )
        .await
        .expect("finish")
    );
    assert!(matches!(listings.try_recv(), Ok(ListingChange::Nzbs)));
    let Ok(ListingChange::Items(items)) = listings.try_recv() else {
        panic!("finishing names the published items");
    };
    assert!(items.contains(&(file.path.clone(), Some(file.id))));
    assert!(items.contains(&(dir.path.clone(), None)));
    assert_eq!(
        db.item_by_path(&file.path).await.expect("query"),
        Some(file.clone()),
        "announced only once queryable"
    );
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));
    assert!(
        db.announced_refreshes()
            .await
            .expect("query")
            .iter()
            .any(|(category, _)| category == "tv"),
        "its Arr refresh is readable once its listings went out"
    );

    assert!(
        !db.finish_job(&history, &[], &[], &[], &[])
            .await
            .expect("finish")
    );
    assert!(!db.remove_job(job.id).await.expect("remove"));
    assert!(
        matches!(listings.try_recv(), Err(TryRecvError::Empty)),
        "no-ops change no listing"
    );

    assert_eq!(db.delete_history(&[job.id]).await.expect("delete"), 1);
    assert!(matches!(listings.try_recv(), Ok(ListingChange::Completed)));
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));
    assert!(
        db.item_by_path(&file.path).await.expect("query").is_some(),
        "deleting history keeps the content"
    );
    assert_eq!(db.delete_history(&[job.id]).await.expect("delete"), 0);
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));

    // Visibility follows the stored state, whatever state the writer read before.
    let health = |state| HealthStatus {
        state,
        ..HealthStatus::default()
    };
    let shown = Some((file.path.clone(), Some(file.id)));
    for (state, announced) in [
        (HealthState::Suspect, false),
        (HealthState::Hidden, true),
        (HealthState::Hidden, false),
        (HealthState::Suspect, true),
    ] {
        db.set_health(file.id, &health(state), Recheck::None)
            .await
            .expect("set health");
        let sent = match listings.try_recv() {
            Ok(ListingChange::Items(items)) => items.first().cloned(),
            Err(TryRecvError::Empty) => None,
            other => panic!("{state:?}: unexpected {other:?}"),
        };
        assert_eq!(
            sent,
            if announced { shown.clone() } else { None },
            "{state:?}"
        );
    }
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));

    db.delete_item(dir.id).await.expect("delete");
    assert!(matches!(listings.try_recv(), Ok(ListingChange::Tree)));
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));

    // Files brought back from another install show like any other.
    let imported = Item::child(&content, "imported job", ItemKind::Directory).expect("valid");
    db.import_items(&[(imported.clone(), HealthStatus::default())], &[])
        .await
        .expect("import");
    let Ok(ListingChange::Items(items)) = listings.try_recv() else {
        panic!("imported items are announced");
    };
    assert_eq!(items.as_ref(), [(imported.path.clone(), None)]);
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));

    let imported = HistoryEntry {
        id: JobId::new(),
        download_dir: Some(imported.id),
        nzb_blob: None,
        ..history
    };
    db.import_history(&[imported])
        .await
        .expect("import history");
    assert!(matches!(listings.try_recv(), Ok(ListingChange::Completed)));
    db.import_history(&[]).await.expect("import nothing");
    assert!(matches!(listings.try_recv(), Err(TryRecvError::Empty)));
}

/// A finished job stores its files' first health checks with its output.
/// The replacement cap: per media and Arr instance, all or nothing for a pack, an
/// unfinished attempt counted once, a user's grant past it, and successor links.
async fn replacement_cap(db: &Db, arr: uuid::Uuid) {
    use infinidysk_db::replacements::{Admission, REPLACEMENT_WINDOW_MS};
    const W: i64 = REPLACEMENT_WINDOW_MS;
    let begin = |item: ItemId, ids: &'static [i64], at: i64| {
        db.begin_replacement(item, "/content/x.mkv", arr, "episode", ids, false, at)
    };
    let allowed = |admission| match admission {
        Admission::Allowed { attempt, .. } => attempt,
        other => panic!("{other:?}"),
    };
    let first_file = ItemId::new();
    let first = allowed(begin(first_file, &[1, 2], 10).await.expect("begin"));
    assert_eq!(
        begin(first_file, &[1, 2], 11).await.expect("begin"),
        Admission::Allowed {
            attempt: first,
            new: false,
            granted: false,
        },
        "an unfinished attempt is used again, not counted twice"
    );
    db.requested_replacement(first, 12).await.expect("update");
    for at in [20, 30] {
        let attempt = allowed(begin(ItemId::new(), &[1], at).await.expect("begin"));
        db.requested_replacement(attempt, at).await.expect("update");
    }
    assert_eq!(
        begin(ItemId::new(), &[3, 1], 40).await.expect("begin"),
        Admission::Capped { until: 10 + W },
        "episode 1 had 3 attempts; the oldest leaves the window first"
    );
    allowed(
        db.begin_replacement(
            ItemId::new(),
            "/p",
            uuid::Uuid::now_v7(),
            "episode",
            &[1],
            false,
            40,
        )
        .await
        .expect("begin"),
    );

    // An unfinished attempt resumed for more episodes needs room for the new ones.
    let resumed = ItemId::new();
    let unfinished = allowed(begin(resumed, &[3], 41).await.expect("begin"));
    assert!(matches!(
        begin(resumed, &[3, 1], 42).await.expect("begin"),
        Admission::Capped { .. }
    ));
    assert!(
        matches!(
            db.begin_replacement(
                resumed,
                "/p",
                uuid::Uuid::now_v7(),
                "episode",
                &[3],
                false,
                43
            )
            .await
            .expect("begin"),
            Admission::Allowed { new: true, .. }
        ),
        "another Arr starts its own attempt"
    );
    assert_eq!(
        begin(resumed, &[3], 43).await.expect("begin"),
        Admission::Allowed {
            attempt: unfinished,
            new: false,
            granted: false,
        },
        "another Arr's newer attempt does not hide this one's"
    );
    db.requested_replacement(unfinished, 44)
        .await
        .expect("update");

    let late = ItemId::new();
    allowed(begin(late, &[1], 10 + W).await.expect("begin"));
    assert!(
        matches!(
            begin(ItemId::new(), &[1], 11 + W).await.expect("begin"),
            Admission::Capped { until } if until == 20 + W
        ),
        "an unfinished attempt counts"
    );

    // The user's grant lets the next repair past the cap, once.
    let granted = ItemId::new();
    assert!(
        db.grant_replacement(granted, "/g", 21 + W)
            .await
            .expect("grant")
    );
    assert!(
        !db.grant_replacement(granted, "/g", 22 + W)
            .await
            .expect("grant")
    );
    let Admission::Allowed {
        attempt: grant,
        new: false,
        granted: true,
    } = begin(granted, &[1], 23 + W).await.expect("begin")
    else {
        panic!("the grant is used");
    };
    db.requested_replacement(grant, 23 + W)
        .await
        .expect("update");
    assert!(matches!(
        begin(granted, &[1], 24 + W).await.expect("begin"),
        Admission::Capped { .. }
    ));

    // A file for episode 1 alone replaces the attempts for episode 1 alone, once; the
    // pack of episodes 1 and 3 waits for a file that covers both.
    let pack = ItemId::new();
    let pack_attempt = allowed(
        db.begin_replacement(pack, "/pack", arr, "episode", &[3, 4], false, 24 + W)
            .await
            .expect("begin"),
    );
    let successor = ItemId::new();
    let linked = db
        .link_replacement(arr, "episode", &[1, 3], successor, 25 + W, "job")
        .await
        .expect("link");
    let items: Vec<_> = linked.iter().map(|r| r.item).collect();
    assert_eq!(items.len(), 4, "the attempts in the window: {items:?}");
    assert!(items.contains(&late) && items.contains(&granted) && items.contains(&resumed));
    assert!(!items.contains(&first_file), "outside the window");
    assert!(!items.contains(&pack), "episode 4 is not covered");
    assert_eq!(
        db.link_replacement(arr, "episode", &[1], successor, 26 + W, "job")
            .await
            .expect("link"),
        []
    );
    assert!(db.replacement_linked(late).await.expect("query"));
    assert!(!db.replacement_linked(pack).await.expect("query"));
    let other = ItemId::new();
    let linked = db
        .link_replacement(arr, "episode", &[3, 4], other, 26 + W, "job")
        .await
        .expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [pack_attempt]
    );
    // A linked attempt does not grow: the successor vouches only for episodes 3 and 4.
    let Admission::Allowed {
        attempt: after_link,
        new: true,
        ..
    } = db
        .begin_replacement(pack, "/pack", arr, "episode", &[3, 4, 5], false, 26 + W)
        .await
        .expect("begin")
    else {
        panic!("a linked attempt is not used again");
    };
    assert_ne!(after_link, pack_attempt);

    // An import delivered again later links only attempts that started before its file
    // was created; a newer attempt waits for its own successor.
    let replayed = ItemId::new();
    let newer = allowed(begin(replayed, &[6], 30 + W).await.expect("begin"));
    assert_eq!(
        db.link_replacement(arr, "episode", &[6], ItemId::new(), 29 + W, "job")
            .await
            .expect("link"),
        []
    );
    let linked = db
        .link_replacement(arr, "episode", &[6], ItemId::new(), 31 + W, "job")
        .await
        .expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [newer]
    );

    // Each outcome is written once, however often it is reported.
    let report = |at| {
        db.report_replacement(
            successor,
            HealthResult::Healthy,
            |_| "passed".to_owned(),
            at,
        )
    };
    assert_eq!(report(27 + W).await.expect("report"), 4);
    assert_eq!(report(28 + W).await.expect("report"), 0);
    let filter = HealthFilter {
        search: Some("CONTENT/X.MKV"),
        result: None,
    };
    let matches = db.health_checks(filter, 10).await.expect("search");
    assert!(matches.iter().any(|(check, _)| check.item_id == late));
    let rows = db.item_checks(late, 5).await.expect("query");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].repair, rows[0].message.as_deref()),
        (Repair::Replaced, Some("passed"))
    );

    db.prune_replacements(i64::MAX).await.expect("prune");
    allowed(begin(ItemId::new(), &[1], 28 + W).await.expect("begin"));
    db.prune_replacements(i64::MAX).await.expect("prune");
}

/// Charges are per media: media an attempt adds later counts from then, continuing an
/// attempt checks what it newly covers, a charge given back frees its slot, an attempt
/// that tracks a replacement the Arr queued by itself charges nothing, and a recent
/// file's first check is kept for a late import.
/// A file created in the same millisecond as a request is not its successor, even when
/// its import was recorded first; a file whose first check ran past the window reports
/// that check to a file it is linked to later; a successor reported to a file once
/// writes one row, however many of its attempts link to it; a known download links only
/// its own file.
async fn replacement_links(db: &Db) {
    use infinidysk_db::replacements::{Admission, REPLACEMENT_WINDOW_MS};
    const W: i64 = REPLACEMENT_WINDOW_MS;
    let arr = uuid::Uuid::now_v7();
    let allowed = |admission| match admission {
        Admission::Allowed { attempt, .. } => attempt,
        other => panic!("{other:?}"),
    };
    let begin = |item: ItemId, ids: &'static [i64], at: i64| {
        db.begin_replacement(item, "/content/z.mkv", arr, "episode", ids, false, at)
    };

    // The import is recorded first, the request starts in the same millisecond, then the
    // import is delivered again: the file was there before the request.
    let tied = ItemId::new();
    let early = ItemId::new();
    let link = |ids: &'static [i64], successor, at| {
        db.link_replacement(arr, "episode", ids, successor, at, "early")
    };
    assert_eq!(link(&[41], early, 5_000).await.expect("link"), []);
    let attempt = allowed(begin(tied, &[41], 5_000).await.expect("begin"));
    assert_eq!(link(&[41], early, 5_000).await.expect("link"), []);
    let resumed = db
        .resume_replacement(tied, arr, "episode", &[41], None, 5_000)
        .await
        .expect("resume");
    assert_eq!(resumed, Some(attempt));
    assert!(!db.replacement_linked(tied).await.expect("query"));
    let linked = link(&[41], ItemId::new(), 5_001).await.expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [attempt]
    );

    // Imports of other media never pair with an attempt, and a pack still needs every
    // piece covered.
    let pack = ItemId::new();
    let pack_attempt = allowed(begin(pack, &[42, 43], 6_000).await.expect("begin"));
    for episode in 44..60 {
        let admission = db
            .begin_replacement(
                ItemId::new(),
                "/o",
                arr,
                "episode",
                &[episode],
                false,
                6_000,
            )
            .await
            .expect("begin");
        allowed(admission);
    }
    let pack_successor = ItemId::new();
    assert_eq!(
        db.link_replacement(arr, "episode", &[42], pack_successor, 6_001, "p")
            .await
            .expect("link"),
        []
    );
    let linked = db
        .link_replacement(arr, "episode", &[42, 43], pack_successor, 6_001, "p")
        .await
        .expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [pack_attempt]
    );

    // An attempt that awaits a known download is replaced only by a file from it.
    let awaiting = ItemId::new();
    let awaited = allowed(begin(awaiting, &[61], 7_000).await.expect("begin"));
    db.await_download(awaited, Some("Grabbed"))
        .await
        .expect("await");
    let link = |successor, download| {
        db.link_replacement(arr, "episode", &[61], successor, 7_001, download)
    };
    assert_eq!(link(ItemId::new(), "other").await.expect("link"), []);
    let linked = link(ItemId::new(), "grabbed").await.expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [awaited]
    );
    // The Arr may name one of our jobs in any form a UUID has; the import names it
    // hyphenated.
    let job = uuid::Uuid::now_v7();
    let compact = ItemId::new();
    let compact_attempt = allowed(begin(compact, &[64], 7_000).await.expect("begin"));
    db.await_download(
        compact_attempt,
        Some(&job.simple().to_string().to_ascii_uppercase()),
    )
    .await
    .expect("await");
    let linked = db
        .link_replacement(
            arr,
            "episode",
            &[64],
            ItemId::new(),
            7_001,
            &job.to_string(),
        )
        .await
        .expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [compact_attempt]
    );
    // Its import recorded first links when the download becomes known.
    let late = ItemId::new();
    let late_attempt = allowed(begin(late, &[62], 7_000).await.expect("begin"));
    db.link_replacement(arr, "episode", &[62], ItemId::new(), 6_999, "known")
        .await
        .expect("link");
    assert!(!db.replacement_linked(late).await.expect("query"));
    db.await_download(late_attempt, Some("known"))
        .await
        .expect("await");
    assert!(db.replacement_linked(late).await.expect("query"));

    // While the repair waits for the Arr's grab, another download's file links nothing:
    // only the grab the wait finds tells which download replaces the file.
    let waiting = ItemId::new();
    let wait = |item, ids: &'static [i64]| {
        db.begin_waiting_replacement(item, "/content/x.mkv", arr, "episode", ids, 7_000)
    };
    let waited = allowed(wait(waiting, &[70]).await.expect("begin"));
    db.link_replacement(arr, "episode", &[70], ItemId::new(), 7_001, "other")
        .await
        .expect("link");
    assert!(!db.replacement_linked(waiting).await.expect("query"));
    db.await_download(waited, Some("Grabbed"))
        .await
        .expect("await");
    assert!(
        !db.replacement_linked(waiting).await.expect("query"),
        "the other download's file stays unlinked"
    );
    let grabbed = ItemId::new();
    db.link_replacement(arr, "episode", &[70], grabbed, 7_002, "grabbed")
        .await
        .expect("link");
    assert_eq!(
        db.replacement_successor(waited).await.expect("query"),
        Some(grabbed)
    );
    // A wait that found no grab links only a file created after the delete that follows.
    let searched = ItemId::new();
    let search = allowed(wait(searched, &[71]).await.expect("begin"));
    db.link_replacement(arr, "episode", &[71], ItemId::new(), 7_001, "during")
        .await
        .expect("link");
    db.found_no_grab(search, 7_002).await.expect("end");
    assert!(!db.replacement_linked(searched).await.expect("query"));
    let after = ItemId::new();
    db.link_replacement(arr, "episode", &[71], after, 7_003, "after")
        .await
        .expect("link");
    assert_eq!(
        db.replacement_successor(search).await.expect("query"),
        Some(after)
    );

    // The successor's first check ran on day 15, past the window of its creation; its
    // import webhook links it after that, and a later check finds damage.
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let file = Item::child(&content, "day15.mkv", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&file), &[])
        .await
        .expect("insert");
    let day15 = file.created_at + W + 86_400_000;
    let message = |r: HealthResult| format!("{r:?}");
    db.report_replacement(file.id, HealthResult::Healthy, message, day15)
        .await
        .expect("report");
    let replaced = ItemId::new();
    let attempt = allowed(
        begin(replaced, &[63], file.created_at - 1)
            .await
            .expect("begin"),
    );
    db.requested_replacement(attempt, file.created_at - 1)
        .await
        .expect("update");
    db.link_replacement(arr, "episode", &[63], file.id, file.created_at, "d")
        .await
        .expect("link");
    let written = db
        .report_replacement(file.id, HealthResult::Damaged, message, day15 + 1)
        .await
        .expect("report");
    assert_eq!(written, 1);
    let rows = db.item_checks(replaced, 5).await.expect("query");
    assert_eq!(
        (rows[0].result, rows[0].message.as_deref()),
        (HealthResult::Healthy, Some("Healthy")),
        "the first check, not the later one"
    );

    // A second attempt of the same file linked to the same successor writes no second row.
    let again = allowed(
        begin(replaced, &[63], file.created_at - 1)
            .await
            .expect("begin"),
    );
    db.link_replacement(arr, "episode", &[63], file.id, file.created_at, "d")
        .await
        .expect("link");
    assert_eq!(
        db.replacement_successor(again).await.expect("query"),
        Some(file.id)
    );
    assert_eq!(
        db.report_replacement(file.id, HealthResult::Healthy, message, day15 + 2)
            .await
            .expect("report"),
        0
    );
    assert_eq!(db.item_checks(replaced, 5).await.expect("query").len(), 1);

    // A linked successor's verdict is reported in the write that stores it: a damaged
    // successor moves on to its own repair, and no later step reports for it.
    let checked = Item::child(&content, "verdict-report.mkv", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&checked), &[])
        .await
        .expect("insert");
    let earlier = ItemId::new();
    let attempt = allowed(
        begin(earlier, &[72], checked.created_at - 1)
            .await
            .expect("begin"),
    );
    db.link_replacement(arr, "episode", &[72], checked.id, checked.created_at, "v")
        .await
        .expect("link");
    assert_eq!(
        db.replacement_successor(attempt).await.expect("query"),
        Some(checked.id)
    );
    let (_, read) = db.health(checked.id).await.expect("query").expect("file");
    let repairing = HealthStatus {
        state: HealthState::Repairing,
        ..read
    };
    let finish = Finish {
        verdict: Some(CheckVerdict {
            result: HealthResult::Damaged,
            message: |path, result| format!("{path} {result:?}"),
        }),
        ..Finish::default()
    };
    assert!(
        db.finish_health(checked.id, &repairing, Recheck::None, Recheck::None, finish)
            .await
            .expect("finish")
    );
    let rows = db.item_checks(earlier, 5).await.expect("query");
    assert_eq!(
        rows.iter()
            .map(|r| (r.result, r.repair, r.message.as_deref()))
            .collect::<Vec<_>>(),
        [(
            HealthResult::Damaged,
            Repair::Replaced,
            Some(format!("{} Damaged", checked.path).as_str())
        )]
    );
    assert_eq!(
        db.report_replacement(checked.id, HealthResult::Damaged, message, day15 + 3)
            .await
            .expect("report"),
        0,
        "reported once"
    );
    db.prune_replacements(i64::MAX).await.expect("prune");
    db.delete_item(file.id).await.expect("delete");
    db.delete_item(checked.id).await.expect("delete");
}

/// A file the user asked to repair, with an unfinished attempt that charged episode 31 and
/// fills its limit through `arr`.
async fn requested_file(db: &Db, name: &str, arr: uuid::Uuid, at: i64) -> Item {
    use infinidysk_db::replacements::{Admission, REPLACEMENT_LIMIT};
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let file = Item::child(&content, name, ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&file), &[])
        .await
        .expect("insert");
    for n in 0..REPLACEMENT_LIMIT {
        let item = if n == 0 { file.id } else { ItemId::new() };
        let admission = db
            .begin_replacement(item, "/q", arr, "episode", &[31], false, at)
            .await
            .expect("begin");
        let Admission::Allowed { attempt, .. } = admission else {
            panic!("capped");
        };
        if n > 0 {
            db.requested_replacement(attempt, at).await.expect("update");
        }
    }
    file
}

/// A health step writes its result only while no repair request arrived since it read
/// the file. A result that ends the repair retires its grant and closes its attempt, whose
/// charge still counts.
async fn repair_requests(db: &Db) {
    use infinidysk_db::replacements::Admission;
    let arr = uuid::Uuid::now_v7();
    let at = 1_000;
    let file = requested_file(db, "requested.mkv", arr, at).await;
    let (_, read) = db.health(file.id).await.expect("query").expect("file");
    assert!(db.request_repair(file.id, at).await.expect("request"));
    let row = |message: &str| HealthCheck {
        created_at: at,
        item_id: file.id,
        path: file.path.clone(),
        result: HealthResult::Healthy,
        repair: Repair::None,
        message: Some(message.to_owned()),
    };
    let healthy = HealthStatus {
        state: HealthState::Healthy,
        ..read
    };
    let stale = db
        .finish_health(
            file.id,
            &healthy,
            Recheck::None,
            Recheck::None,
            Finish {
                check: Some(&row("stale")),
                ends_repair: true,
                ..Finish::default()
            },
        )
        .await
        .expect("finish");
    assert!(!stale, "a request made during the step wins");
    assert!(
        !db.set_health(file.id, &healthy, Recheck::None)
            .await
            .expect("set"),
        "a plain write of the older status is refused the same way"
    );
    let (_, current) = db.health(file.id).await.expect("query").expect("file");
    assert_eq!(current.state, HealthState::Repairing);
    assert_eq!(current.repair_request, read.repair_request + 1);
    assert_eq!(db.item_checks(file.id, 5).await.expect("query").len(), 0);
    assert!(
        !db.grant_replacement(file.id, &file.path, at)
            .await
            .expect("grant"),
        "the request keeps its grant"
    );
    let given_up = HealthStatus {
        state: HealthState::ActionNeeded,
        ..current
    };
    assert!(
        db.finish_health(
            file.id,
            &given_up,
            Recheck::None,
            Recheck::None,
            Finish {
                check: Some(&row("ended")),
                ends_repair: true,
                ..Finish::default()
            },
        )
        .await
        .expect("finish")
    );
    let (_, ended) = db.health(file.id).await.expect("query").expect("file");
    assert_eq!(ended.state, HealthState::ActionNeeded);
    assert_eq!(db.item_checks(file.id, 5).await.expect("query").len(), 1);
    assert!(
        matches!(
            db.begin_replacement(file.id, "/q", arr, "episode", &[31], false, at + 1)
                .await
                .expect("begin"),
            Admission::Capped { .. }
        ),
        "no grant is left, the attempt is closed, and its charge counts"
    );
    db.delete_item(file.id).await.expect("delete");
}

/// A request the Arr accepts closes the attempts it replaced; an import recorded before
/// the wait it ends still links it; a file reports to a predecessor once per successor; a
/// search limit stops an admission before it charges anything; and a check's verdict is
/// kept with its result.
async fn takeovers_and_late_records(db: &Db) {
    use infinidysk_db::replacements::{Admission, REPLACEMENT_LIMIT};
    let arr = uuid::Uuid::now_v7();
    let at = 2_000;
    let begin = |item: ItemId, ids: &'static [i64], search: bool, at: i64| {
        db.begin_replacement(item, "/t", arr, "episode", ids, search, at)
    };

    // The user's grant took over from an unfinished attempt; the request it paid for
    // closes that attempt too, so a later automatic repair cannot continue its charge.
    let file = requested_file(db, "takeover.mkv", arr, at).await;
    assert!(
        db.grant_replacement(file.id, &file.path, at)
            .await
            .expect("grant")
    );
    let Admission::Allowed {
        attempt: taken,
        granted: true,
        ..
    } = begin(file.id, &[31], false, at + 1).await.expect("begin")
    else {
        panic!("the grant pays");
    };
    let (_, status) = db.health(file.id).await.expect("query").expect("file");
    let hidden = HealthStatus {
        state: HealthState::Hidden,
        ..status
    };
    let replaced = Finish {
        replaced: Some((taken, at + 1)),
        ..Finish::default()
    };
    assert!(
        db.finish_health(file.id, &hidden, Recheck::None, Recheck::None, replaced)
            .await
            .expect("hide")
    );
    assert_eq!(
        db.hiding_replacement(file.id, arr, at + 1)
            .await
            .expect("query"),
        Some(taken)
    );
    assert!(
        matches!(
            begin(file.id, &[31], false, at + 2).await.expect("begin"),
            Admission::Capped { .. }
        ),
        "the attempt the request replaced is closed, and its charge counts"
    );
    db.delete_item(file.id).await.expect("delete");

    // A request that replaced an attempt still waiting for the Arr's grab ends that wait:
    // the Arr's next download is the request's, so the closed attempt is not given it.
    let other = uuid::Uuid::now_v7();
    let file = requested_file(db, "superseded.mkv", other, at).await;
    let open = db
        .resume_replacement(file.id, other, "episode", &[31], None, at)
        .await
        .expect("resume")
        .expect("the file's attempt");
    let Admission::Allowed {
        attempt: waiting, ..
    } = db
        .begin_waiting_replacement(file.id, &file.path, other, "season", &[1], at)
        .await
        .expect("begin")
    else {
        panic!("the season has room");
    };
    assert_eq!(
        db.waiting_replacement(file.id, other).await.expect("query"),
        Some(waiting)
    );
    let (_, status) = db.health(file.id).await.expect("query").expect("file");
    let hidden = HealthStatus {
        state: HealthState::Hidden,
        ..status
    };
    let replaced = Finish {
        replaced: Some((open, at + 1)),
        ..Finish::default()
    };
    assert!(
        db.finish_health(file.id, &hidden, Recheck::None, Recheck::None, replaced)
            .await
            .expect("hide")
    );
    assert_eq!(
        db.waiting_replacement(file.id, other).await.expect("query"),
        None,
        "the closed attempt no longer waits"
    );
    db.delete_item(file.id).await.expect("delete");

    // The import of the download the Arr queued arrives before the wait is recorded.
    let early = ItemId::new();
    let link = |ids: &'static [i64], successor, imported_at, download| {
        db.link_replacement(arr, "episode", ids, successor, imported_at, download)
    };
    assert_eq!(
        link(&[32], early, at + 10, "Download-1")
            .await
            .expect("link"),
        []
    );
    let waiting = db
        .track_replacement(
            ItemId::new(),
            "/w",
            arr,
            "episode",
            &[32],
            Some("download-1"),
            at + 11,
        )
        .await
        .expect("track");
    assert_eq!(
        db.replacement_successor(waiting).await.expect("query"),
        Some(early)
    );
    // With several downloads queued, a file created after the wait started.
    let later = ItemId::new();
    link(&[33], later, at + 13, "d").await.expect("link");
    let timed = db
        .track_replacement(ItemId::new(), "/t", arr, "episode", &[33], None, at + 12)
        .await
        .expect("track");
    assert_eq!(
        db.replacement_successor(timed).await.expect("query"),
        Some(later)
    );
    // An unfinished attempt resumed to wait for a download already imported.
    let resumed = ItemId::new();
    let unfinished = begin(resumed, &[34], false, at + 14).await.expect("begin");
    let imported = ItemId::new();
    assert_eq!(
        link(&[34], imported, at + 13, "dl-2").await.expect("link"),
        []
    );
    let resumed = db
        .resume_replacement(resumed, arr, "episode", &[34], Some("DL-2"), at + 15)
        .await
        .expect("resume");
    assert!(matches!(unfinished, Admission::Allowed { attempt, .. } if Some(attempt) == resumed));
    assert_eq!(
        db.replacement_successor(resumed.expect("resumed"))
            .await
            .expect("query"),
        Some(imported)
    );

    // A second attempt linked to the same successor reports nothing again.
    let pair = ItemId::new();
    let successor = ItemId::new();
    begin(pair, &[35], false, at + 20).await.expect("begin");
    assert_eq!(
        link(&[35], successor, at + 21, "d5")
            .await
            .expect("link")
            .len(),
        1
    );
    let report = || {
        db.report_replacement(
            successor,
            HealthResult::Healthy,
            |_| "passed".to_owned(),
            at + 22,
        )
    };
    assert_eq!(report().await.expect("report"), 1);
    let again = db
        .track_replacement(pair, "/p", arr, "episode", &[35], Some("d5"), at + 23)
        .await
        .expect("track");
    assert_eq!(
        db.replacement_successor(again).await.expect("query"),
        Some(successor)
    );
