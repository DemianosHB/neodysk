use infinidysk_core::{BlobId, ItemId, ItemKind, JobId};
use infinidysk_db::{
    ArrOwner, CheckVerdict, Db, Defect, Error, FileQuery, FileSort, Finish, FirstCheck, Handoff,
    HealthCheck, HealthFilter, HealthMetadata, HealthResult, HealthState, HealthStatus,
    HistoryEntry, HistoryQuery, Item, JobStatus, ListingChange, MediaProbe, OwnedFile,
    ProbeAttempt, ProbeOutcome, QueueEntry, Recheck, Rejection, Repair, SubtreeStats,
    UnownedDelete, UserAction,
};
use uuid::Uuid;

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
        db.due_health_work(101, false, 1).await.expect("due repair")[0]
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
    assert_eq!(
        db.rejection("rel", &[], 10).await.expect("query"),
        Rejection::Name
    );
    assert_eq!(
        db.rejection("other", &["c@d"], 10).await.expect("query"),
        Rejection::Articles
    );
    assert_eq!(
        db.rejection("rel", &["c@d"], 10).await.expect("query"),
        Rejection::Articles,
        "an article match wins over a name match"
    );
    assert_eq!(
        db.rejection("other", &["x@y"], 10).await.expect("query"),
        Rejection::None
    );
    // Past the first batch of compared ids, a late article match still counts.
    let early: Vec<String> = (0..1200).map(|i| format!("early-{i}@x")).collect();
    let mut late: Vec<&str> = early.iter().map(String::as_str).collect();
    assert_eq!(
        db.rejection("other", &late, 10).await.expect("query"),
        Rejection::None
    );
    late.push("c@d");
    assert_eq!(
        db.rejection("other", &late, 10).await.expect("query"),
        Rejection::Articles
    );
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
    assert_eq!(
        db.rejection("other", &["e@f"], 10).await.expect("query"),
        Rejection::Articles
    );
    assert_eq!(db.rejected_releases(10).await.expect("query"), listed);
    assert_eq!(db.rejected_releases(50).await.expect("query"), []);
    assert_eq!(
        db.rejection("rel", &["a@b"], 50).await.expect("query"),
        Rejection::None,
        "expired"
    );
    // Rejected again after it expired, the name is a new rejection: the ids of the
    // expired one stay expired.
    db.reject_release("rel", &["g@h"], 50, 90)
        .await
        .expect("reject");
    assert_eq!(
        db.rejection("other", &["g@h"], 60).await.expect("query"),
        Rejection::Articles
    );
    assert_eq!(
        db.rejection("other", &["a@b"], 60).await.expect("query"),
        Rejection::None,
        "an expired id is not rejected again"
    );
    db.prune_rejected_releases(90).await.expect("prune");
    assert_eq!(
        db.rejection("other", &["c@d"], 0).await.expect("query"),
        Rejection::None
    );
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
    db.write_config_durable(&[("providers", "[2]")], &["sab"])
        .await
        .expect("write");
    assert_eq!(
        db.config().await.expect("query"),
        [("providers".into(), "[2]".into())]
    );
    // The durable write's connection did not go back to the pool.
    db.write_config(&[("sab", "{}")], &[]).await.expect("write");
    db.write_config(&[], &["sab"]).await.expect("write");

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
        external_id: None,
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
    deferred_admission(db).await;
    replacement_charges(db).await;
    repair_requests(db).await;
    replacement_links(db).await;
    album_replacements(db, arr, &content).await;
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
    // Marking finished jobs as seen hides both completions and failures at or before the cutoff.
    let seen = HistoryQuery {
        finished_after: Some(history.created_at),
        ..at_cutoff
    };
    assert_eq!(history_ids(db, seen).await, (vec![], 0));
    let unseen = HistoryQuery {
        finished_after: Some(history.created_at - 1),
        ..at_cutoff
    };
    let (rows, total) = history_ids(db, unseen).await;
    assert_eq!(total, 3);
    assert!(rows.contains(&stored_failure));
    let unseen_recent = HistoryQuery {
        finished_after: Some(history.created_at - 1),
        ..recent
    };
    assert_eq!(history_ids(db, unseen_recent).await, (both.clone(), 2));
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
    db.rename_owner(a, Some(7), "/tv/S/e.mkv", "/tv/S/f.mkv")
        .await
        .expect("rename");
    let forget = |arr, which| async move { db.forget_owners(arr, &which).await.expect("forget") };
    assert_eq!(forget(a, OwnedFile::Path("/tv/S/e.mkv".into())).await, []);
    let mut owners = db.owner_instances(ep.id).await.expect("query");
    owners.sort_unstable();
    assert_eq!(owners, [a.min(b), a.max(b)], "renamed, not forgotten");
    // A delayed upgrade delete at the same path does not touch an owner with another file id.
    assert_eq!(
        forget(
            a,
            OwnedFile::File {
                id: 99,
                path: "/tv/S/f.mkv".into()
            }
        )
        .await,
        []
    );
    // An in-place override clears the file id while keeping ownership; a rename under the
    // new id still matches by path.
    assert!(db.clear_owner_file(a, 7).await.expect("clear"));
    assert!(
        !db.clear_owner_file(a, 7).await.expect("clear"),
        "nothing left to clear"
    );
    assert_eq!(db.owner_file(a, ep.id).await.expect("query"), None);
    db.rename_owner(a, Some(12), "/tv/S/f.mkv", "/tv/S/g.mkv")
        .await
        .expect("rename after override");
    // The rename moves the path but gives no id: another download may have imported the
    // file, and only a lookup that checks the import history may give it.
    let cleared = ArrOwner {
        item: ep.id,
        file_id: None,
        path: "/tv/S/g.mkv".into(),
        remap_pending: false,
    };
    assert_eq!(
        db.owners(a).await.expect("query"),
        std::slice::from_ref(&cleared)
    );
    db.refile_owner(a, &cleared, 12).await.expect("refile");
    // A rename for an unknown id never hijacks an owner that still holds its own id.
    db.rename_owner(a, Some(13), "/tv/S/g.mkv", "/tv/S/h.mkv")
        .await
        .expect("rename mismatch");
    assert_eq!(db.owners(a).await.expect("query")[0].path, "/tv/S/g.mkv");
    assert_eq!(
        forget(
            a,
            OwnedFile::File {
                id: 12,
                path: "/tv/S/g.mkv".into()
            }
        )
        .await,
        [],
        "b still owns it"
    );
    assert_eq!(db.owners(a).await.expect("query"), []);
    assert_eq!(forget(b, OwnedFile::Under("/tv".into())).await, []);
    assert_eq!(forget(b, OwnedFile::Under("/tv2/".into())).await, [ep.id]);
    db.record_owner(a, ep.id, Some(9), "/tv/x.mkv", None)
        .await
        .expect("record");
    let owner = ArrOwner {
        item: ep.id,
        file_id: Some(9),
        path: "/tv/x.mkv".into(),
        remap_pending: false,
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
        remap_pending: false,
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
        remap_pending: false,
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

    // A client delete refuses a folder with an owned file anywhere below it, never takes the
    // folders above what it names, and forgets the history row only when the folder goes.
    let mut client_job = Item::child(&content, "client", ItemKind::Directory).expect("valid");
    let job_nzb = BlobId::new();
    client_job.nzb_blob = Some(job_nzb);
    let sub = Item::child(&client_job, "sub", ItemKind::Directory).expect("valid");
    let owned = Item::child(&sub, "owned.mkv", ItemKind::NzbFile).expect("valid");
    let loose = Item::child(&client_job, "loose.mkv", ItemKind::NzbFile).expect("valid");
    let client_job_id = JobId::new();
    let client_history = HistoryEntry {
        id: client_job_id,
        created_at: 1,
        file_name: "client.nzb".into(),
        job_name: "client".into(),
        category: "manual".into(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(client_job.id),
        nzb_blob: Some(job_nzb),
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(
        &client_history,
        &[
            client_job.clone(),
            sub.clone(),
            owned.clone(),
            loose.clone(),
        ],
        &[(job_nzb, b"nzb")],
    )
    .await
    .expect("add_history");
    let owner = ArrOwner {
        item: owned.id,
        file_id: Some(12),
        path: "/tv/owned.mkv".into(),
        remap_pending: false,
    };
    db.record_owner(a, owned.id, owner.file_id, &owner.path, None)
        .await
        .expect("record");
    assert_eq!(
        db.delete_unowned_exact(client_job.id, true, Some(client_job_id))
            .await
            .expect("delete"),
        UnownedDelete::Owned
    );
    assert!(db.item(loose.id).await.expect("query").is_some());
    assert!(
        db.history_entry(client_job_id)
            .await
            .expect("query")
            .is_some(),
        "a refused delete keeps the history row"
    );
    assert_eq!(
        db.delete_unowned_exact(loose.id, false, None)
            .await
            .expect("delete"),
        UnownedDelete::Removed
    );
    assert_eq!(db.item(loose.id).await.expect("query"), None);
    assert_eq!(
        db.forget_owner(a, &owner).await.expect("forget"),
        Some(owned.id)
    );
    assert_eq!(
        db.delete_unowned_exact(sub.id, false, None)
            .await
            .expect("delete"),
        UnownedDelete::NotEmpty
    );
    assert!(db.item(owned.id).await.expect("query").is_some());
    assert_eq!(
        db.delete_unowned_exact(sub.id, true, None)
            .await
            .expect("delete"),
        UnownedDelete::Removed
    );
    assert!(
        db.item(client_job.id).await.expect("query").is_some(),
        "the emptied job folder stays"
    );
    assert!(
        db.blob(job_nzb).await.expect("query").is_some(),
        "with its NZB"
    );
    assert_eq!(
        db.delete_unowned_exact(client_job.id, false, Some(client_job_id))
            .await
            .expect("delete"),
        UnownedDelete::Removed
    );
    assert_eq!(db.item(client_job.id).await.expect("query"), None);
    assert_eq!(
        db.history_entry(client_job_id).await.expect("query"),
        None,
        "folder and history row go in the same transaction"
    );
    assert_eq!(
        db.blob(job_nzb).await.expect("query"),
        None,
        "and the NZB blob is released once both are gone"
    );
    assert_eq!(
        db.delete_unowned_exact(ItemId::new(), false, None)
            .await
            .expect("delete"),
        UnownedDelete::NotFound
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
    // History retention is a setting now: days, or `None` to keep history forever.
    assert_eq!(
        db.history_retention_ms(),
        Some(30 * 24 * 60 * 60 * 1000),
        "30 days by default"
    );
    db.set_history_retention_days(Some(7));
    assert_eq!(
        db.history_retention_ms(),
        Some(7 * 24 * 60 * 60 * 1000),
        "a configured window"
    );
    db.set_history_retention_days(None);
    assert_eq!(
        db.history_retention_ms(),
        None,
        "None keeps history forever"
    );
    db.delete_item(ep.id).await.expect("delete");
    assert_eq!(
        db.item(out.id).await.expect("query"),
        None,
        "an emptied job folder goes"
    );
    assert!(db.item(content.id).await.expect("query").is_some());
    unlinked(db).await;
    outside_history(db).await;
    unread_jobs(db).await;
    first_checks(db).await;
    playback_reports_leave_files_that_take_none_alone(db).await;
    files_that_need_action(db).await;
    guarded_writes_for_files_that_need_action(db).await;
    user_requests_for_files_that_need_action(db).await;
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
        external_id: None,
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
            reservation: None,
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
            reservation: None,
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
        reservation: None,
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
        .link_replacement(arr, "episode", &[1, 3], &[], successor, 25 + W, "job")
        .await
        .expect("link");
    let items: Vec<_> = linked.iter().map(|r| r.item).collect();
    assert_eq!(items.len(), 4, "the attempts in the window: {items:?}");
    assert!(items.contains(&late) && items.contains(&granted) && items.contains(&resumed));
    assert!(!items.contains(&first_file), "outside the window");
    assert!(!items.contains(&pack), "episode 4 is not covered");
    assert_eq!(
        db.link_replacement(arr, "episode", &[1], &[], successor, 26 + W, "job")
            .await
            .expect("link"),
        []
    );
    assert!(db.replacement_linked(late).await.expect("query"));
    assert!(!db.replacement_linked(pack).await.expect("query"));
    let other = ItemId::new();
    let linked = db
        .link_replacement(arr, "episode", &[3, 4], &[], other, 26 + W, "job")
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
        db.link_replacement(arr, "episode", &[6], &[], ItemId::new(), 29 + W, "job")
            .await
            .expect("link"),
        []
    );
    let linked = db
        .link_replacement(arr, "episode", &[6], &[], ItemId::new(), 31 + W, "job")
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
        db.link_replacement(arr, "episode", ids, &[], successor, at, "early")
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
        db.link_replacement(arr, "episode", &[42], &[], pack_successor, 6_001, "p")
            .await
            .expect("link"),
        []
    );
    let linked = db
        .link_replacement(arr, "episode", &[42, 43], &[], pack_successor, 6_001, "p")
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
        db.link_replacement(arr, "episode", &[61], &[], successor, 7_001, download)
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
            &[],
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
    db.link_replacement(arr, "episode", &[62], &[], ItemId::new(), 6_999, "known")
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
    db.link_replacement(arr, "episode", &[70], &[], ItemId::new(), 7_001, "other")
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
    db.link_replacement(arr, "episode", &[70], &[], grabbed, 7_002, "grabbed")
        .await
        .expect("link");
    assert_eq!(
        db.replacement_successor(waited).await.expect("query"),
        Some(grabbed)
    );
    // A wait that found no grab links only a file created after the delete that follows.
    let searched = ItemId::new();
    let search = allowed(wait(searched, &[71]).await.expect("begin"));
    db.link_replacement(arr, "episode", &[71], &[], ItemId::new(), 7_001, "during")
        .await
        .expect("link");
    db.found_no_grab(search, 7_002).await.expect("end");
    assert!(!db.replacement_linked(searched).await.expect("query"));
    let after = ItemId::new();
    db.link_replacement(arr, "episode", &[71], &[], after, 7_003, "after")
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
    db.link_replacement(arr, "episode", &[63], &[], file.id, file.created_at, "d")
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
    db.link_replacement(arr, "episode", &[63], &[], file.id, file.created_at, "d")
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
    db.link_replacement(
        arr,
        "episode",
        &[72],
        &[],
        checked.id,
        checked.created_at,
        "v",
    )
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

/// An album or book holds several files while its media is one id, so its replacements link
/// through the library file the import deleted, never through the id alone (#361).
async fn album_replacements(db: &Db, arr: uuid::Uuid, parent: &Item) {
    use infinidysk_db::replacements::Admission;

    let now = infinidysk_db::now_ms();
    let album = Item::child(parent, "replacement-album", ItemKind::Directory).expect("valid");
    let (one, two) = (
        Item::child(&album, "01.flac", ItemKind::NzbFile).expect("valid"),
        Item::child(&album, "02.flac", ItemKind::NzbFile).expect("valid"),
    );
    db.insert(&[album.clone(), one.clone(), two.clone()], &[])
        .await
        .expect("insert");
    db.record_owner(arr, one.id, Some(11), "/music/A/01.flac", None)
        .await
        .expect("owner");
    db.record_owner(arr, two.id, Some(12), "/music/A/02.flac", None)
        .await
        .expect("owner");
    let begin = |item: ItemId| {
        db.begin_replacement(item, "/music/A/x.flac", arr, "album", &[7], false, now)
    };
    let Admission::Allowed { attempt: first, .. } = begin(one.id).await.expect("begin") else {
        panic!("the first track is admitted");
    };
    let Admission::Allowed {
        attempt: second, ..
    } = begin(two.id).await.expect("begin")
    else {
        panic!("the second track is admitted");
    };
    assert_ne!(first, second);

    let linked = db
        .link_replacement(
            arr,
            "album",
            &[7],
            &["/music/A/02.flac"],
            ItemId::new(),
            now + 1,
            "job",
        )
        .await
        .expect("link");
    assert_eq!(
        linked.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        [second],
        "only the track whose file the import deleted"
    );
    assert!(db.replacement_linked(two.id).await.expect("query"));
    assert!(!db.replacement_linked(one.id).await.expect("query"));

    let linked = db
        .link_replacement(arr, "album", &[7], &[], ItemId::new(), now + 2, "other")
        .await
        .expect("link");
    assert_eq!(
        linked,
        [],
        "without the file it deleted, an album id cannot tell which track replaced which"
    );
    assert!(!db.replacement_linked(one.id).await.expect("query"));
    db.delete_item(album.id).await.expect("delete");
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

/// The first check passes. A reader returns while the transaction is
/// reserving the search, before any Arr call has been dispatched.
async fn deferred_admission(db: &Db) {
    use infinidysk_db::replacements::{Admission, RepairStep};
    let now = infinidysk_db::now_ms();
    let arr = uuid::Uuid::now_v7();
    let file = requested_file(db, "held.mkv", arr, now).await;
    assert!(db.request_repair(file.id, now).await.expect("grant"));
    for step in [
        RepairStep::Wait,
        RepairStep::Fallback(None),
        RepairStep::Search(uuid::Uuid::now_v7()),
    ] {
        let checked = std::cell::Cell::new(false);
        let result = db
            .admit_repair(&file, arr, "episode", &[31], step, || {
                checked.replace(true).then_some(123)
            })
            .await
            .expect("admission");
        assert_eq!(result, Admission::Deferred { until: 123 });
        assert!(
            db.health(file.id)
                .await
                .expect("read")
                .expect("file")
                .1
                .manual_repair
        );
        assert_eq!(
            db.pending_fallback(file.id, arr).await.expect("fallback"),
            None
        );
        assert_eq!(
            db.waiting_replacement(file.id, arr).await.expect("wait"),
            None
        );
    }
    // A paused blocklist gives back every slot in its pack. A search by
    // another caller and the resumed search must each keep their own slots.
    let ids = &[31, 32];
    let admit = |step| db.admit_repair(&file, arr, "episode", ids, step, || None);
    let Admission::Allowed {
        attempt,
        reservation: Some(held),
        ..
    } = admit(RepairStep::Wait).await.expect("wait")
    else {
        panic!("the wait has room");
    };
    assert_eq!(
        db.waiting_replacement(file.id, arr)
            .await
            .expect("waiting attempt"),
        Some(attempt)
    );
    assert!(
        db.reserve_searches(arr, "episode", ids, now)
            .await
            .expect("other search")
    );
    db.release_unsent_search(held).await.expect("release wait");
    // The grab has disappeared from history. A direct search must end the
    // abandoned wait so the file it brings can report its health.
    let Admission::Allowed {
        attempt: continued, ..
    } = admit(RepairStep::Replace(None)).await.expect("resume")
    else {
        panic!("the same attempt has room");
    };
    assert_eq!(continued, attempt);
    assert_eq!(
        db.waiting_replacement(file.id, arr)
            .await
            .expect("ended wait"),
        None
    );
    db.release_unsent_search(held)
        .await
        .expect("already released");
    for &id in ids {
        assert!(
            db.reserve_searches(arr, "episode", &[id], now)
                .await
                .expect("last slot")
        );
        assert!(
            !db.reserve_searches(arr, "episode", &[id], now)
                .await
                .expect("limit")
        );
    }
    let imported = ItemId::new();
    db.link_replacement(
        arr,
        "episode",
        ids,
        &[],
        imported,
        infinidysk_db::now_ms() + 1,
        "new",
    )
    .await
    .expect("import");
    assert_eq!(
        db.replacement_successor(attempt)
            .await
            .expect("linked file"),
        Some(imported)
    );
    db.delete_item(file.id).await.expect("delete");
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
        db.link_replacement(arr, "episode", ids, &[], successor, imported_at, download)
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
    assert_eq!(
        link(&[35], successor, at + 21, "d5").await.expect("link"),
        []
    );
    assert_eq!(report().await.expect("report"), 0);
    assert_eq!(db.item_checks(pair, 5).await.expect("query").len(), 1);

    // At the search limit, an admission charges nothing and leaves a grant unused.
    for _ in 0..infinidysk_db::SEARCH_LIMIT {
        assert!(
            db.reserve_searches(arr, "episode", &[36], at + 30)
                .await
                .expect("reserve")
        );
    }
    let granted = ItemId::new();
    assert!(
        db.grant_replacement(granted, "/g", at + 30)
            .await
            .expect("grant")
    );
    for item in [ItemId::new(), granted] {
        assert_eq!(
            begin(item, &[36], true, at + 30).await.expect("begin"),
            Admission::SearchLimited
        );
    }
    assert!(
        !db.grant_replacement(granted, "/g", at + 30)
            .await
            .expect("grant"),
        "the grant is still unused"
    );
    for _ in 0..REPLACEMENT_LIMIT {
        assert!(matches!(
            begin(ItemId::new(), &[36], false, at + 31)
                .await
                .expect("begin"),
            Admission::Allowed { .. }
        ));
    }

    // A check's verdict is kept with its result, and not when a request superseded it.
    let file = requested_file(db, "verdict.mkv", uuid::Uuid::now_v7(), at).await;
    let (_, read) = db.health(file.id).await.expect("query").expect("file");
    let healthy = HealthStatus {
        state: HealthState::Healthy,
        ..read
    };
    let finish = |result| Finish {
        verdict: Some(CheckVerdict {
            result,
            message: |_, _| String::new(),
        }),
        ends_repair: true,
        ..Finish::default()
    };
    assert!(db.request_repair(file.id, at).await.expect("request"));
    let stale = db
        .finish_health(
            file.id,
            &healthy,
            Recheck::None,
            Recheck::None,
            finish(HealthResult::Damaged),
        )
        .await
        .expect("finish");
    assert!(!stale);
    assert_eq!(db.replacement_result(file.id).await.expect("query"), None);
    let (_, current) = db.health(file.id).await.expect("query").expect("file");
    let healthy = HealthStatus {
        state: HealthState::Healthy,
        ..current
    };
    assert!(
        db.finish_health(
            file.id,
            &healthy,
            Recheck::None,
            Recheck::None,
            finish(HealthResult::Healthy),
        )
        .await
        .expect("finish")
    );
    assert_eq!(
        db.replacement_result(file.id).await.expect("query"),
        Some(HealthResult::Healthy)
    );
    db.delete_item(file.id).await.expect("delete");
}

async fn replacement_charges(db: &Db) {
    use infinidysk_db::replacements::{Admission, REPLACEMENT_WINDOW_MS};
    const W: i64 = REPLACEMENT_WINDOW_MS;
    const DAY: i64 = 86_400_000;
    let arr = uuid::Uuid::now_v7();
    let begin = |item: ItemId, ids: &'static [i64], at: i64| {
        db.begin_replacement(item, "/content/y.mkv", arr, "episode", ids, false, at)
    };
    let charge = |attempt, item: ItemId, ids: &'static [i64], at: i64| {
        db.charge_replacement(
            attempt,
            item,
            "/content/y.mkv",
            arr,
            "episode",
            ids,
            false,
            at,
        )
    };
    let allowed = |admission| match admission {
        Admission::Allowed { attempt, .. } => attempt,
        other => panic!("{other:?}"),
    };
    let fill = |id: &'static [i64], times: usize, at: i64| async move {
        for _ in 0..times {
            let attempt = allowed(begin(ItemId::new(), id, at).await.expect("begin"));
            db.requested_replacement(attempt, at).await.expect("update");
        }
    };

    // Episode 6 joins an attempt started on day 0 on day 13 and counts from day 13.
    let first = ItemId::new();
    let attempt = allowed(begin(first, &[5], 0).await.expect("begin"));
    assert_eq!(
        begin(first, &[5, 6], 13 * DAY).await.expect("begin"),
        Admission::Allowed {
            attempt,
            new: false,
            granted: false,
            reservation: None,
        }
    );
    db.requested_replacement(attempt, 13 * DAY)
        .await
        .expect("update");
    fill(&[6], 2, 13 * DAY).await;
    db.prune_replacements(15 * DAY - W).await.expect("prune");
    assert_eq!(
        begin(ItemId::new(), &[6], 15 * DAY).await.expect("begin"),
        Admission::Capped {
            until: 13 * DAY + W
        },
        "episode 6 counts from when it joined"
    );

    // Continuing a finished attempt checks the media it newly covers.
    let hidden = ItemId::new();
    let hid = allowed(begin(hidden, &[7], 15 * DAY).await.expect("begin"));
    db.requested_replacement(hid, 15 * DAY)
        .await
        .expect("update");
    assert!(matches!(
        charge(hid, hidden, &[7, 6], 15 * DAY + 1)
            .await
            .expect("charge"),
        Admission::Capped { .. }
    ));
    fill(&[7], 2, 15 * DAY).await;
    assert!(
        matches!(
            begin(ItemId::new(), &[7], 15 * DAY + 3)
                .await
                .expect("begin"),
            Admission::Capped { .. }
        ),
        "episode 7 stays charged"
    );

    // Tracking a replacement the Arr queued charges nothing; the file from that download
    // replaces the tracked one although it arrived first, a file from another does not.
    let queued = ItemId::new();
    let track = || {
        db.track_replacement(
            queued,
            "/q",
            arr,
            "episode",
            &[9],
            Some("Queued-1"),
            16 * DAY,
        )
    };
    let tracked = track().await.expect("track");
    assert_eq!(track().await.expect("track"), tracked, "tracked once");
    fill(&[9], 3, 16 * DAY).await;
    let link = |download| {
        db.link_replacement(
            arr,
            "episode",
            &[9],
            &[],
            ItemId::new(),
            16 * DAY - 1,
            download,
        )
    };
    assert_eq!(link("other").await.expect("link"), []);
    let linked = link("queued-1").await.expect("link");
    assert_eq!(linked.iter().map(|r| r.item).collect::<Vec<_>>(), [queued]);

    // A queued download the Arr found later does not inherit the charge of the request
    // before it: it is tracked apart, and the delete after it fails needs room.
    let spent = ItemId::new();
    let paid = allowed(begin(spent, &[20], 17 * DAY).await.expect("begin"));
    db.requested_replacement(paid, 17 * DAY)
        .await
        .expect("update");
    fill(&[20], 2, 17 * DAY).await;
    let track_spent = |download| {
        db.track_replacement(
            spent,
            "/s",
            arr,
            "episode",
            &[20],
            Some(download),
            17 * DAY + 1,
        )
    };
    let other = track_spent("d2").await.expect("track");
    assert_ne!(other, paid);
    assert_eq!(
        track_spent("D2").await.expect("track"),
        other,
        "the same wait"
    );
    assert_ne!(
        track_spent("d3").await.expect("track"),
        other,
        "another download"
    );
    let fallback = || charge(other, spent, &[20], 17 * DAY + 2);
    assert!(matches!(
        fallback().await.expect("charge"),
        Admission::Capped { .. }
    ));
    // The user's unused grant admits that first destructive call.
    assert!(
        db.grant_replacement(spent, "/s", 17 * DAY + 2)
            .await
            .expect("grant")
    );
    assert!(matches!(
        fallback().await.expect("charge"),
        Admission::Allowed { granted: true, .. }
    ));
    // A continued attempt that was pruned meanwhile is started again as a new request:
    // refused at the limit, and paid for by the user's unused grant.
    let pruned = ItemId::new();
    let gone = uuid::Uuid::now_v7();
    let restart = || charge(gone, pruned, &[20], 17 * DAY + 3);
    assert!(matches!(
        restart().await.expect("charge"),
        Admission::Capped { .. }
    ));
    assert!(
        db.grant_replacement(pruned, "/p", 17 * DAY + 3)
            .await
            .expect("grant")
    );
    assert!(
        matches!(
            restart().await.expect("charge"),
            Admission::Allowed { granted: true, .. }
        ),
        "the grant pays for an attempt that was pruned"
    );
    assert!(
        db.grant_replacement(pruned, "/p", 17 * DAY + 4)
            .await
            .expect("grant"),
        "the grant was used up"
    );
    // An attempt that has its successor is not continued either. That file vouches for
    // the media the attempt covered when linked, so a delete that also covers episode
    // 141 is a new attempt.
    let done = ItemId::new();
    let linked = allowed(begin(done, &[140], 19 * DAY).await.expect("begin"));
    db.requested_replacement(linked, 19 * DAY)
        .await
        .expect("update");
    db.link_replacement(
        arr,
        "episode",
        &[140],
        &[],
        ItemId::new(),
        19 * DAY + 1,
        "d",
    )
    .await
    .expect("link");
    assert!(db.replacement_linked(done).await.expect("query"));
    let Admission::Allowed {
        attempt: next,
        new: true,
        ..
    } = charge(linked, done, &[140, 141], 19 * DAY + 2)
        .await
        .expect("charge")
    else {
        panic!("a linked attempt is not continued");
    };
    assert_ne!(next, linked);

    // An attempt that awaits a known download is linked only by a file from it.
    let awaiting = ItemId::new();
    db.track_replacement(
        awaiting,
        "/a",
        arr,
        "episode",
        &[21],
        Some("want"),
        18 * DAY,
    )
    .await
    .expect("track");
    let link = |download| {
        db.link_replacement(
            arr,
            "episode",
            &[21],
            &[],
            ItemId::new(),
            18 * DAY + 1,
            download,
        )
    };
    assert_eq!(link("unrelated").await.expect("link"), []);
    let linked = link("want").await.expect("link");
    assert_eq!(
        linked.iter().map(|r| r.item).collect::<Vec<_>>(),
        [awaiting]
    );

    // The user's grant belongs to the repair they asked for: the fallback it pays for
    // uses it up even with room, so a later automatic repair finds the limit.
    let asked = ItemId::new();
    let grant = |at| db.grant_replacement(asked, "/u", at);
    assert!(grant(19 * DAY).await.expect("grant"));
    let waited = db
        .track_replacement(asked, "/u", arr, "episode", &[23], Some("d"), 19 * DAY)
        .await
        .expect("track");
    let fallback = |at| charge(waited, asked, &[23], at);
    assert!(matches!(
        fallback(19 * DAY + 1).await.expect("charge"),
        Admission::Allowed { attempt, granted: true, .. } if attempt == waited
    ));
    db.requested_replacement(waited, 19 * DAY + 1)
        .await
        .expect("update");
    fill(&[23], 2, 19 * DAY + 2).await;
    assert!(
        matches!(
            begin(asked, &[23], 19 * DAY + 3).await.expect("begin"),
            Admission::Capped { .. }
        ),
        "the grant was used"
    );

    // At the limit, a granted fallback whose Arr call ended unclearly is retried on the
    // same charge.
    let unclear = ItemId::new();
    fill(&[24], 3, 19 * DAY).await;
    assert!(
        db.grant_replacement(unclear, "/c", 19 * DAY)
            .await
            .expect("grant")
    );
    let tracked = db
        .track_replacement(unclear, "/c", arr, "episode", &[24], Some("want"), 19 * DAY)
        .await
        .expect("track");
    let fallback = |at| charge(tracked, unclear, &[24], at);
    assert!(matches!(
        fallback(19 * DAY + 1).await.expect("charge"),
        Admission::Allowed { granted: true, .. }
    ));
    assert!(matches!(
        fallback(19 * DAY + 2).await.expect("charge"),
        Admission::Allowed { attempt, granted: false, .. } if attempt == tracked
    ));

    // A fallback search's successor is a file created from when it started, stored
    // before its call: one created during the wait before it does not claim the file,
    // and one an import delivers while the call is in flight does.
    let fell_back = ItemId::new();
    let waiting = db
        .track_replacement(
            fell_back,
            "/f",
            arr,
            "episode",
            &[25],
            Some("failed"),
            20 * DAY,
        )
        .await
        .expect("track");
    allowed(
        charge(waiting, fell_back, &[25], 20 * DAY + 10)
            .await
            .expect("charge"),
    );
    db.start_fallback(waiting, 20 * DAY + 10)
        .await
        .expect("start");
    let during_wait = db
        .link_replacement(
            arr,
            "episode",
            &[25],
            &[],
            ItemId::new(),
            20 * DAY + 5,
            "unrelated",
        )
        .await
        .expect("link");
    assert!(
        !during_wait.iter().any(|r| r.item == fell_back),
        "{during_wait:?}"
    );
    let in_flight = db
        .link_replacement(
            arr,
            "episode",
            &[25],
            &[],
            ItemId::new(),
            20 * DAY + 11,
            "fallback",
        )
        .await
        .expect("link");
    assert_eq!(
        in_flight.iter().map(|r| r.item).collect::<Vec<_>>(),
        [fell_back]
    );

    // A fallback search started near the end of its wait's window links a successor
    // created after that window: the window counts from the search.
    let late = ItemId::new();
    let late_wait = db
        .track_replacement(late, "/l", arr, "episode", &[26], Some("late"), 21 * DAY)
        .await
        .expect("track");
    let searched = 21 * DAY + W - 10;
    allowed(
        charge(late_wait, late, &[26], searched)
            .await
            .expect("charge"),
    );
    db.start_fallback(late_wait, searched).await.expect("start");
    let after_window = db
        .link_replacement(
            arr,
            "episode",
            &[26],
            &[],
            ItemId::new(),
            21 * DAY + W + 5,
            "f",
        )
        .await
        .expect("link");
    assert_eq!(
        after_window.iter().map(|r| r.item).collect::<Vec<_>>(),
        [late]
    );

    // The first conclusive check of a recent file is kept.
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let file = Item::child(&content, "kept.mkv", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&file), &[])
        .await
        .expect("insert");
    let report =
        |result| db.report_replacement(file.id, result, |_| "checked".to_owned(), file.created_at);
    report(HealthResult::Damaged).await.expect("report");
    report(HealthResult::Healthy).await.expect("report");
    assert_eq!(
        db.replacement_result(file.id).await.expect("query"),
        Some(HealthResult::Damaged)
    );
    // A file linked after its first check reports that check, whatever a later one says.
    let replaced = ItemId::new();
    let at = file.created_at - 1;
    let attempt = db
        .begin_replacement(replaced, "/r", arr, "episode", &[22], false, at)
        .await
        .expect("begin");
    db.requested_replacement(allowed(attempt), at)
        .await
        .expect("update");
    db.link_replacement(arr, "episode", &[22], &[], file.id, file.created_at, "job")
        .await
        .expect("link");
    let written = db
        .report_replacement(
            file.id,
            HealthResult::Healthy,
            |r| format!("{r:?}"),
            file.created_at,
        )
        .await
        .expect("report");
    assert_eq!(written, 1);
    let rows = db.item_checks(replaced, 5).await.expect("query");
    assert_eq!(
        (rows[0].result, rows[0].message.as_deref()),
        (HealthResult::Damaged, Some("Damaged"))
    );
    db.prune_replacements(i64::MAX).await.expect("prune");
    assert_eq!(db.replacement_result(file.id).await.expect("query"), None);
    db.delete_item(file.id).await.expect("delete");
}

async fn first_checks(db: &Db) {
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let job = QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "first.nzb".into(),
        job_name: "first".into(),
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
    let dir = Item::child(&content, "first", ItemKind::Directory).expect("valid");
    let good = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
    let mut broken = Item::child(&dir, "b.mp4", ItemKind::NzbFile).expect("valid");
    let meta = BlobId::new();
    broken.meta_blob = Some(meta);
    broken.nzb_blob = Some(job.nzb_blob);
    let healthy = FirstCheck {
        status: HealthStatus {
            state: HealthState::Healthy,
            last_check: Some(5),
            next_check: Some(6),
            ..HealthStatus::default()
        },
        result: HealthResult::Healthy,
        message: None,
        defect: None,
        analyze: true,
    };
    let defect = Defect {
        offset: 32,
        size: 1 << 40,
        seen_at: 5,
        source: 3,
    };
    let suspect = FirstCheck {
        status: HealthStatus {
            state: HealthState::Suspect,
            next_check: Some(7),
            ..healthy.status
        },
        result: HealthResult::Damaged,
        message: Some("broken".into()),
        defect: Some(defect),
        analyze: false,
    };
    let history = HistoryEntry {
        id: job.id,
        created_at: 2,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    let checks = [(good.id, healthy.clone()), (broken.id, suspect.clone())];
    let items = [dir, good.clone(), broken.clone()];
    assert!(
        db.finish_job(&history, &items, &[(meta, b"original")], &checks, &[])
            .await
            .expect("finish")
    );
    for (item, check) in [(&good, &healthy), (&broken, &suspect)] {
        let (_, status) = db.health(item.id).await.expect("query").expect("stored");
        assert_eq!(status, check.status);
        let recorded = HealthCheck {
            created_at: 5,
            item_id: item.id,
            path: item.path.clone(),
            result: check.result,
            repair: Repair::None,
            message: check.message.clone(),
        };
        assert_eq!(db.item_checks(item.id, 5).await.expect("query"), [recorded]);
    }
    // A passing import check is kept for the import webhook; first evidence is not.
    assert_eq!(
        db.replacement_result(good.id).await.expect("query"),
        Some(HealthResult::Healthy)
    );
    assert_eq!(db.replacement_result(broken.id).await.expect("query"), None);
    let probe = db.media_probe(good.id).await.expect("query");
    assert_eq!(
        (probe.requested_at, probe.structural_hold),
        (Some(5), false)
    );
    let probe = db.media_probe(broken.id).await.expect("query");
    assert_eq!(
        (probe.requested_at, probe.defect, probe.structural_hold),
        (None, Some(defect), true)
    );

    // A playback miss starts the article confirmation interval even while
    // a container hold is pending. A late structural check must not undo it.
    let id = broken.id;
    let (_, generation) = db
        .item_meta_generation(id)
        .await
        .expect("query")
        .expect("stored");
    let observed = HealthMetadata {
        id: meta,
        generation,
        changed: Some(b"hole"),
    };
    assert!(
        db.report_playback(id, Some(observed))
            .await
            .expect("report")
    );
    let (_, reported) = db.health(id).await.expect("query").expect("stored");
    assert!(reported.suspect_since.is_some());
    assert_eq!(reported.recheck, Recheck::Playback);
    // Even with a matching request revision a stale blob cannot reinstate the hold.
    let finish = Finish {
        metadata: Some(HealthMetadata {
            changed: None,
            ..observed
        }),
        structural: Some(infinidysk_db::Structural {
            defect: Some(defect),
            hold: true,
        }),
        ..Finish::default()
    };
    let saved = db
        .finish_health(id, &reported, Recheck::Playback, Recheck::None, finish)
        .await
        .expect("finish");
    assert!(!saved);
    assert!(!db.media_probe(id).await.expect("probe").structural_hold);
    assert_eq!(
        db.blob(meta).await.expect("query").expect("stored"),
        b"hole"
    );

    // A failed step may defer its own check, never a newer playback request.
    db.postpone_health(id, 10, suspect.status.repair_request)
        .await
        .expect("postpone stale step");
    let (_, due) = db.health(id).await.expect("query").expect("stored");
    assert_eq!(due, reported);
    db.postpone_health(id, 10, reported.repair_request)
        .await
        .expect("postpone current step");
    let (_, deferred) = db.health(id).await.expect("query").expect("stored");
    assert_eq!(deferred.recheck, Recheck::Deferred);
    assert_eq!(deferred.next_check, Some(10));
    // A manual request the failed step leaves unanswered stays as a retry.
    db.request_recheck(id, Recheck::User)
        .await
        .expect("request");
    db.postpone_health(id, 20, reported.repair_request)
        .await
        .expect("postpone manual request");
    let (_, manual) = db.health(id).await.expect("query").expect("stored");
    assert_eq!(
        (manual.recheck, manual.next_check),
        (Recheck::Deferred, Some(20))
    );
    let degraded = HealthStatus {
        state: HealthState::Degraded,
        suspect_since: None,
        ..manual
    };
    assert!(
        db.set_health_recheck(id, &degraded, Recheck::Deferred, Recheck::Deferred)
            .await
            .expect("commit degraded verdict")
    );
    // A slow enqueue may finish past its deadline. The retry still belongs
    // to this step until a newer write supersedes it.
    let retry = infinidysk_db::now_ms() + 60_000;
    assert!(
        db.reschedule_health(id, &degraded, Some(retry), Recheck::Deferred)
            .await
            .expect("back off after a slow enqueue")
    );
    let (_, manual) = db.health(id).await.expect("query").expect("stored");

    // A restored schedule replaces only the retry date its step left. A newer write that
    // moved the date (an eviction, a wake-up) or the request revision keeps its schedule.
    for stale in [
        HealthStatus {
            next_check: Some(retry - 1),
            ..manual
        },
        HealthStatus {
            repair_request: manual.repair_request - 1,
            ..manual
        },
        HealthStatus {
            state: HealthState::Healthy,
            ..manual
        },
    ] {
        assert!(
            !db.reschedule_health(id, &stale, Some(99), Recheck::None)
                .await
                .expect("reschedule stale step")
        );
        assert_eq!(
            db.health(id).await.expect("query").expect("stored").1,
            manual
        );
    }
    // Simulate a wake at the exact retry timestamp, even if the scheduler's
    // clock still reads an earlier time. The state and deadline stay identical.
    db.wake_par2(job.nzb_blob, retry).await.expect("wake");
    assert!(
        !db.reschedule_health(id, &manual, Some(99), Recheck::None)
            .await
            .expect("restore after wake")
    );
    let (_, woken) = db.health(id).await.expect("query").expect("stored");
    assert_eq!(
        (woken.next_check, woken.recheck),
        (Some(retry), Recheck::Deferred)
    );
    assert!(
        db.reschedule_health(id, &woken, Some(99), Recheck::None)
            .await
            .expect("reschedule current step")
    );
    let (_, restored) = db.health(id).await.expect("query").expect("stored");
    assert_eq!(
        restored,
        HealthStatus {
            next_check: Some(99),
            recheck: Recheck::None,
            ..woken
        }
    );
}

/// A playback report on a file that takes none — repairing, hidden or ignored — or on an
/// item that is gone matches no row, and must still count as handled: the caller reads
/// `false` as "merge and report again", so a `false` here would retry against a file whose
/// state and layout never change, forever. Only a stale observation is `false`.
async fn playback_reports_leave_files_that_take_none_alone(db: &Db) {
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let dir = Item::child(&content, "reports", ItemKind::Directory).expect("valid");
    let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
    let meta = BlobId::new();
    file.meta_blob = Some(meta);
    db.insert(&[dir, file.clone()], &[(meta, b"meta")])
        .await
        .expect("insert");
    assert!(db.request_repair(file.id, 1).await.expect("request repair"));
    let (_, repairing) = db.health(file.id).await.expect("query").expect("stored");
    assert_eq!(repairing.state, HealthState::Repairing);
    for state in [
        HealthState::Repairing,
        HealthState::Hidden,
        HealthState::Ignored,
    ] {
        let status = HealthStatus { state, ..repairing };
        if state != HealthState::Repairing {
            assert!(
                db.set_health(file.id, &status, Recheck::None)
                    .await
                    .expect("store state")
            );
        }
        let (blob, generation) = db
            .item_meta_generation(file.id)
            .await
            .expect("query")
            .expect("stored");
        let observed = HealthMetadata {
            id: blob,
            generation,
            changed: Some(b"hole"),
        };
        assert!(
            db.report_playback(file.id, Some(observed))
                .await
                .expect("report"),
            "{state:?} takes no report and counts as handled"
        );
        assert!(
            db.report_playback(file.id, None).await.expect("report"),
            "{state:?} takes no report without holes either"
        );
        assert_eq!(
            db.health(file.id).await.expect("query").expect("stored").1,
            status,
            "{state:?} keeps its state, its schedule and its request revision"
        );
        assert!(
            !db.report_playback(file.id, Some(observed))
                .await
                .expect("report"),
            "{state:?} reports a stale observation as false"
        );
    }
    db.delete_item(file.id).await.expect("delete");
    assert!(
        db.report_playback(file.id, None).await.expect("report"),
        "a vanished item takes no report and counts as handled"
    );
}

/// The Health page's list of files that need action: newest first, paged, with why repair
/// gave up and the newest check, and counted as the summary counts them.
async fn files_that_need_action(db: &Db) {
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let dir = Item::child(&content, "needs-action", ItemKind::Directory).expect("valid");
    let mut items = vec![dir.clone()];
    let mut blobs = Vec::new();
    for (n, name) in ["old.mkv", "mid.mkv", "new.mkv", "healthy.mkv"]
        .into_iter()
        .enumerate()
    {
        let mut file = Item::child(&dir, name, ItemKind::NzbFile).expect("valid");
        file.created_at = 1_000 + i64::try_from(n).expect("small");
        let blob = BlobId::new();
        file.meta_blob = Some(blob);
        items.push(file);
        blobs.push((blob, b"meta".as_slice()));
    }
    // Without metadata a file is never checked, so it is not counted either.
    let bare = Item::child(&dir, "bare.mkv", ItemKind::NzbFile).expect("valid");
    items.push(bare.clone());
    db.insert(&items, &blobs).await.expect("insert");
    let [old, mid, new, healthy] = [&items[1], &items[2], &items[3], &items[4]];
    let needs_action = HealthStatus {
        state: HealthState::ActionNeeded,
        ..HealthStatus::default()
    };
    for item in [old, mid, new, &bare, &dir] {
        db.set_health(item.id, &needs_action, Recheck::None)
            .await
            .expect("state");
    }
    let check = |item: &Item, at, repair, message: &str| HealthCheck {
        created_at: at,
        item_id: item.id,
        path: item.path.clone(),
        result: HealthResult::Missing,
        repair,
        message: Some(message.to_owned()),
    };
    for row in [
        check(old, 10, Repair::ActionNeeded, "first give-up"),
        check(old, 20, Repair::ActionNeeded, "automatic repair is off"),
        check(old, 30, Repair::None, "12 of 40 articles are missing"),
        check(mid, 10, Repair::None, "3 of 40 articles are missing"),
        check(healthy, 10, Repair::ActionNeeded, "not listed"),
    ] {
        db.record_health_check(&row).await.expect("check");
    }

    let list = db.action_needed(2, 0).await.expect("list");
    let (page, total) = (list.files, list.total);
    assert_eq!(total, 3);
    let ids: Vec<_> = page.iter().map(|f| f.item.id).collect();
    assert_eq!(ids, [new.id, mid.id], "newest first");
    assert_eq!((page[0].reason.as_deref(), &page[0].latest), (None, &None));
    assert_eq!(page[1].reason, None, "a routine check is not a reason");
    let list = db.action_needed(2, 2).await.expect("list");
    let (page, total) = (list.files, list.total);
    assert_eq!(total, 3);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].item.id, old.id);
    assert_eq!(
        page[0].reason.as_deref(),
        Some("automatic repair is off"),
        "the newest give-up is the reason"
    );
    let latest = page[0].latest.as_ref().expect("checked");
    assert_eq!(
        (latest.created_at, latest.repair, latest.message.as_deref()),
        (30, Repair::None, Some("12 of 40 articles are missing"))
    );
    let summary = db.health_summary().await.expect("summary");
    assert!(summary.contains(&(HealthState::ActionNeeded, total)));
    let all = db.action_needed_ids().await.expect("ids");
    assert_eq!(all, [new.id, mid.id, old.id], "every file, in page order");
}

/// Writes for files that need action check the state in their own transaction: a file
/// that left the state, or is gone, is left alone and says why.
async fn guarded_writes_for_files_that_need_action(db: &Db) {
    use infinidysk_db::Guarded;
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let mut files = Vec::new();
    let mut blobs = Vec::new();
    let mut items = Vec::new();
    let mut folders = Vec::new();
    for name in ["check", "repair", "remove", "healthy"] {
        // A job folder, so a removal takes the folder it leaves empty with it.
        let mut dir =
            Item::child(&content, &format!("guarded-{name}"), ItemKind::Directory).expect("valid");
        dir.nzb_blob = Some(BlobId::new());
        let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
        let blob = BlobId::new();
        file.meta_blob = Some(blob);
        blobs.push((blob, b"meta".as_slice()));
        folders.push(dir.clone());
        items.push(dir);
        items.push(file.clone());
        files.push(file);
    }
    let nzbs: Vec<_> = folders
        .iter()
        .filter_map(|dir| dir.nzb_blob)
        .map(|blob| (blob, b"nzb".as_slice()))
        .collect();
    db.insert(&items, &[blobs.as_slice(), nzbs.as_slice()].concat())
        .await
        .expect("insert");
    let [check, repair, remove, healthy] = [&files[0], &files[1], &files[2], &files[3]];
    for (file, state) in [
        (check, HealthState::ActionNeeded),
        (repair, HealthState::ActionNeeded),
        (remove, HealthState::ActionNeeded),
        (healthy, HealthState::Healthy),
    ] {
        let status = HealthStatus {
            state,
            repair_attempts: 3,
            last_check: Some(5),
            next_check: Some(9_999),
            ..HealthStatus::default()
        };
        db.set_health(file.id, &status, Recheck::None)
            .await
            .expect("state");
    }
    let gone = ItemId::new();
    let unchanged = |status: HealthStatus| (status.state, status.repair_attempts);

    // Re-check: starts over with the budget reset and a check due.
    let (_, running) = db.health(check.id).await.expect("query").expect("file");
    assert_eq!(
        db.restart_action_needed(check.id, Some(UserAction::Recheck))
            .await
            .expect("write"),
        Guarded::Applied
    );
    let (_, status) = db.health(check.id).await.expect("query").expect("file");
    assert_eq!(
        (status.state, status.repair_attempts, status.recheck),
        (HealthState::Unchecked, 0, Recheck::User)
    );
    assert_eq!(status.last_check, Some(5), "its history is kept");
    assert!(
        !db.set_health(check.id, &running, Recheck::None)
            .await
            .expect("write"),
        "a check that read the file before the request does not undo it"
    );
    let (_, status) = db.health(check.id).await.expect("query").expect("file");
    assert_eq!(unchanged(status), (HealthState::Unchecked, 0));
    assert_eq!(
        db.restart_action_needed(check.id, Some(UserAction::Recheck))
            .await
            .expect("write"),
        Guarded::LeftState,
        "a second request finds it unchecked"
    );

    // Repair: moves to repairing.
    assert_eq!(
        db.request_repair_in_state(repair.id, 10, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::Applied
    );
    let (_, status) = db.health(repair.id).await.expect("query").expect("file");
    assert_eq!(status.state, HealthState::Repairing);

    // Remove: the file goes, and its download folder with it.
    assert_eq!(
        db.delete_item_in_state(remove.id, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::Applied
    );
    assert_eq!(db.item(remove.id).await.expect("query"), None);
    assert_eq!(db.item(folders[2].id).await.expect("query"), None);
    assert_eq!(db.blob(blobs[2].0).await.expect("query"), None);

    // A folder is never removed here, whatever its state.
    assert_eq!(
        db.delete_item_in_state(folders[3].id, HealthState::Unchecked)
            .await
            .expect("write"),
        Guarded::NotFound
    );
    assert!(db.item(folders[3].id).await.expect("query").is_some());

    // A file that recovered is left alone by every write.
    assert_eq!(
        db.restart_action_needed(healthy.id, Some(UserAction::Recheck))
            .await
            .expect("write"),
        Guarded::LeftState
    );
    assert_eq!(
        db.request_repair_in_state(healthy.id, 10, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::LeftState
    );
    assert_eq!(
        db.delete_item_in_state(healthy.id, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::LeftState
    );
    let (_, status) = db.health(healthy.id).await.expect("query").expect("file");
    assert_eq!(unchanged(status), (HealthState::Healthy, 3));

    // So is an id with no file.
    assert_eq!(
        db.restart_action_needed(gone, Some(UserAction::Recheck))
            .await
            .expect("write"),
        Guarded::NotFound
    );
    assert_eq!(
        db.request_repair_in_state(gone, 10, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::NotFound
    );
    assert_eq!(
        db.delete_item_in_state(gone, HealthState::ActionNeeded)
            .await
            .expect("write"),
        Guarded::NotFound
    );
    // The unguarded request keeps its answer.
    assert!(!db.request_repair(gone, 10).await.expect("write"));
}

/// The Health page actions record what the user asked for; a file that needs action again
/// shows it, and a file that works again forgets it.
async fn user_requests_for_files_that_need_action(db: &Db) {
    use infinidysk_db::UserRequest;
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let mut items = Vec::new();
    let mut blobs = Vec::new();
    let mut files = Vec::new();
    for name in ["recheck", "replace"] {
        let dir = Item::child(&content, &format!("requested-{name}"), ItemKind::Directory)
            .expect("valid");
        let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
        let blob = BlobId::new();
        file.meta_blob = Some(blob);
        blobs.push((blob, b"meta".as_slice()));
        items.push(dir);
        items.push(file.clone());
        files.push(file);
    }
    db.insert(&items, &blobs).await.expect("insert");
    let [recheck, replace] = [&files[0], &files[1]];
    // A health step writes with the request counter it read.
    let set = |id: ItemId, state: HealthState| async move {
        let (_, current) = db.health(id).await.expect("query").expect("file");
        let status = HealthStatus { state, ..current };
        assert!(
            db.set_health(id, &status, Recheck::None)
                .await
                .expect("state")
        );
    };
    let requested = |id: ItemId| async move {
        db.action_needed(1_000, 0)
            .await
            .expect("list")
            .files
            .into_iter()
            .find(|file| file.item.id == id)
            .expect("listed")
            .requested
    };
    set(recheck.id, HealthState::ActionNeeded).await;
    set(replace.id, HealthState::ActionNeeded).await;
    let before = db.awaiting_user_action().await.expect("count");
    assert_eq!(requested(recheck.id).await, None, "nothing was asked yet");

    db.restart_action_needed(recheck.id, Some(UserAction::Recheck))
        .await
        .expect("write");
    db.request_repair_in_state(replace.id, 10, HealthState::ActionNeeded)
        .await
        .expect("write");
    assert_eq!(db.awaiting_user_action().await.expect("count"), before + 2);

    // Repair gives up again: the request stays on record.
    set(recheck.id, HealthState::ActionNeeded).await;
    set(replace.id, HealthState::ActionNeeded).await;
    assert_eq!(db.awaiting_user_action().await.expect("count"), before);
    let asked = requested(recheck.id).await.expect("kept");
    assert_eq!(asked.action, UserAction::Recheck);
    assert_eq!(
        requested(replace.id).await,
        Some(UserRequest {
            action: UserAction::Replacement,
            at: 10
        })
    );

    // A file that works again forgets it.
    set(replace.id, HealthState::Healthy).await;
    set(replace.id, HealthState::ActionNeeded).await;
    assert_eq!(requested(replace.id).await, None);

    // Explorer's requests record nothing, and clear what the Health page asked before.
    db.request_repair(recheck.id, 20).await.expect("write");
    assert_eq!(db.awaiting_user_action().await.expect("count"), before);
    set(recheck.id, HealthState::ActionNeeded).await;
    assert_eq!(requested(recheck.id).await, None);
    db.restart_action_needed(recheck.id, Some(UserAction::Recheck))
        .await
        .expect("write");
    set(recheck.id, HealthState::ActionNeeded).await;
    db.restart_action_needed(recheck.id, None)
        .await
        .expect("write");
    assert_eq!(db.awaiting_user_action().await.expect("count"), before);
    set(recheck.id, HealthState::ActionNeeded).await;
    assert_eq!(requested(recheck.id).await, None);
}

async fn history_ids(db: &Db, q: HistoryQuery<'_>) -> (Vec<JobId>, u64) {
    let (rows, total) = db.history_page(&q).await.expect("history");
    (rows.into_iter().map(|(h, _)| h.id).collect(), total)
}

/// Requests coalesce, hidden files wait, completion keeps newer requests and metadata.
async fn media_probes(db: &Db, open: &Item, hidden: &Item) {
    assert!(db.request_media_probe(hidden.id, 5).await.expect("request"));
    assert!(db.request_media_probe(open.id, 10).await.expect("request"));
    assert!(
        db.request_media_probe(open.id, 20).await.expect("request"),
        "a coalesced request is accepted"
    );
    let (item, at) = db
        .next_media_probe()
        .await
        .expect("query")
        .expect("pending");
    assert_eq!((item.id, at), (open.id, 10), "hidden files wait");
    let found = ProbeAttempt {
        at: 30,
        outcome: ProbeOutcome::Discovered,
        reason: None,
        info: Some("{\"v\":1}"),
    };
    db.finish_media_probe(open.id, 9, &found)
        .await
        .expect("finish");
    assert_eq!(
        db.media_probe(open.id).await.expect("query").requested_at,
        Some(10),
        "a newer request survives"
    );
    db.finish_media_probe(open.id, 10, &found)
        .await
        .expect("finish");
    let failed = ProbeAttempt {
        at: 40,
        outcome: ProbeOutcome::Inconclusive,
        reason: Some("timed out"),
        info: None,
    };
    db.finish_media_probe(open.id, 10, &failed)
        .await
        .expect("finish");
    let defect = Defect {
        offset: 1 << 33,
        size: 4,
        seen_at: 50,
        source: -7,
    };
    db.set_structural(open.id, Some(&defect), true)
        .await
        .expect("set");
    db.set_structural(ItemId::new(), Some(&defect), true)
        .await
        .expect("gone items are skipped");
    let dir = db
        .item(open.parent.expect("has a parent"))
        .await
        .expect("query")
        .expect("exists");
    let gone = Item::child(&dir, "gone.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(std::slice::from_ref(&gone), &[])
        .await
        .expect("insert");
    db.delete_item(gone.id).await.expect("delete");
    assert!(
        !db.request_media_probe(gone.id, 1)
            .await
            .expect("a deleted item is skipped")
    );
    assert_eq!(
        db.media_probe(gone.id).await.expect("query"),
        MediaProbe::default()
    );
    assert!(
        !db.request_media_probe(ItemId::new(), 1)
            .await
            .expect("query"),
        "unknown items are skipped"
    );
    assert_eq!(
        db.media_probe(open.id).await.expect("query"),
        MediaProbe {
            requested_at: None,
            attempted_at: Some(40),
            outcome: Some(ProbeOutcome::Inconclusive),
            reason: Some("timed out".into()),
            info: Some("{\"v\":1}".into()),
            info_at: Some(30),
            defect: Some(defect),
            structural_hold: true,
        },
        "a failed attempt keeps the last metadata"
    );
    assert_eq!(
        db.media_probe(hidden.id).await.expect("query").requested_at,
        Some(5)
    );
}

/// Unlinked-file cleanup: only files outside every download in history go, then the
/// folders that leaves empty.
/// A finished download `name` in category folder `cat` created at `created`: the folder,
/// two files and, with `extra`, a subfolder with a file.
fn unread_tree(cat: &Item, name: &str, created: i64, extra: bool) -> Vec<Item> {
    let mut dir = Item::child(cat, name, ItemKind::Directory).expect("valid");
    dir.created_at = created;
    let mut items = vec![dir.clone()];
    for file in ["a.mkv", "b.mkv"] {
        let mut item = Item::child(&dir, file, ItemKind::NzbFile).expect("valid");
        item.size = Some(5);
        item.created_at = created;
        items.push(item);
    }
    if extra {
        let mut sub = Item::child(&dir, "extras", ItemKind::Directory).expect("valid");
        sub.created_at = created;
        let mut file = Item::child(&sub, "c.mkv", ItemKind::NzbFile).expect("valid");
        file.created_at = created;
        items.extend([sub, file]);
    }
    items
}

fn unread_entry(id: JobId, dir: ItemId, status: JobStatus, created_at: i64) -> HistoryEntry {
    HistoryEntry {
        id,
        created_at,
        file_name: "x.nzb".into(),
        job_name: "x".into(),
        category: "Unread".into(),
        status,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    }
}

/// Remove unread downloads: which downloads qualify, how reads are stamped, and what a
/// removal takes.
async fn unread_jobs(db: &Db) {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "Unread", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&cat), &[])
        .await
        .expect("insert");

    // Completed, with its history row, which finished after the folder was made.
    let done = unread_tree(&cat, "done", 10, false);
    let (done_job, nzb) = (JobId::new(), BlobId::new());
    let mut done_dir = done[0].clone();
    done_dir.nzb_blob = Some(nzb);
    let done: Vec<Item> = std::iter::once(done_dir)
        .chain(done[1..].iter().cloned())
        .collect();
    db.add_history(
        &HistoryEntry {
            nzb_blob: Some(nzb),
            ..unread_entry(done_job, done[0].id, JobStatus::Completed, 50)
        },
        &done,
        &[(nzb, b"nzb")],
    )
    .await
    .expect("history");
    // History pruned: only the job stamp on the folder is left.
    let pruned = unread_tree(&cat, "pruned", 20, false);
    db.insert(&pruned, &[]).await.expect("insert");
    let pruned_job = JobId::new();
    assert_eq!(
        db.stamp_jobs(&[(pruned[0].path.clone(), pruned_job)])
            .await
            .expect("stamp"),
        1
    );
    // Failed.
    let failed = unread_tree(&cat, "failed", 30, false);
    db.add_history(
        &unread_entry(JobId::new(), failed[0].id, JobStatus::Failed, 40),
        &failed,
        &[],
    )
    .await
    .expect("history");
    // A failed duplicate names an earlier download's folder.
    let shared = unread_tree(&cat, "shared", 30, false);
    db.add_history(
        &unread_entry(JobId::new(), shared[0].id, JobStatus::Failed, 35),
        &shared,
        &[],
    )
    .await
    .expect("history");
    db.import_history(&[unread_entry(
        JobId::new(),
        shared[0].id,
        JobStatus::Completed,
        36,
    )])
    .await
    .expect("history");
    // Another job's row names a folder inside the download.
    let deep = unread_tree(&cat, "deep", 30, true);
    db.add_history(
        &unread_entry(JobId::new(), deep[0].id, JobStatus::Completed, 30),
        &deep,
        &[],
    )
    .await
    .expect("history");
    db.import_history(&[unread_entry(
        JobId::new(),
        deep[3].id,
        JobStatus::Failed,
        31,
    )])
    .await
    .expect("history");

    let cutoff = 1_000;
    let roots = async |cutoff| -> Vec<infinidysk_db::UnreadRoot> {
        db.unread_roots(cutoff)
            .await
            .expect("query")
            .into_iter()
            .filter(|r| r.path.starts_with("/content/Unread/"))
            .collect()
    };
    let found = roots(cutoff).await;
    let names: Vec<&str> = found
        .iter()
        .map(|r| r.path.rsplit('/').next().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        ["pruned", "deep", "done"],
        "oldest first; failed and shared stay"
    );
    let (pruned_root, deep_root, done_root) = (&found[0], &found[1], &found[2]);
    assert_eq!(pruned_root.job, pruned_job);
    assert_eq!(
        pruned_root.completed_ms, 20,
        "the folder's time once history is gone"
    );
    assert_eq!(pruned_root.history_category, None);
    assert_eq!(pruned_root.folder_category, "Unread");
    assert_eq!(done_root.completed_ms, 50, "a later completion wins");
    assert_eq!(done_root.history_category.as_deref(), Some("Unread"));
    assert_eq!(roots(49).await.len(), 2, "finished after the cutoff");

    // Another job's history inside the tree keeps all of it.
    let members = db.unread_members(deep_root).await.expect("query");
    assert_eq!(members.len(), 5);
    assert_eq!(
        members
            .iter()
            .filter(|m| m.other_history)
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        [deep[3].id]
    );
    assert!(
        !db.delete_unread_download(deep_root, &members, cutoff)
            .await
            .expect("delete")
    );
    assert!(db.item(deep[0].id).await.expect("query").is_some());

    // Reads: stamped at most once a day, and a fresh one keeps both siblings.
    let (a, b) = (&pruned[1], &pruned[2]);
    assert_eq!(
        db.note_external_read(a.id, 900).await.expect("note"),
        Some(900)
    );
    assert_eq!(
        db.note_external_read(a.id, 900 + DAY - 1)
            .await
            .expect("note"),
        Some(900),
        "within a day the stored stamp stays"
    );
    assert_eq!(
        db.note_external_read(pruned[0].id, 900)
            .await
            .expect("note"),
        None
    );
    assert_eq!(
        db.note_external_read(ItemId::new(), 900)
            .await
            .expect("note"),
        None
    );
    let members = db.unread_members(pruned_root).await.expect("query");
    assert_eq!(
        members
            .iter()
            .find(|m| m.id == a.id)
            .and_then(|m| m.read_ms),
        Some(900)
    );
    assert!(
        !db.delete_unread_download(pruned_root, &members, cutoff)
            .await
            .expect("delete")
    );
    assert!(db.item(b.id).await.expect("query").is_some());

    // A file replaced since the check, same count, keeps the download.
    let members = db.unread_members(done_root).await.expect("query");
    db.delete_item(done[2].id).await.expect("delete");
    let replacement = Item::child(&done[0], "c.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(std::slice::from_ref(&replacement), &[])
        .await
        .expect("insert");
    assert_eq!(
        db.unread_members(done_root).await.expect("query").len(),
        members.len()
    );
    assert!(
        !db.delete_unread_download(done_root, &members, cutoff)
            .await
            .expect("delete")
    );

    // The download and its history go together; the category and the kept NZB stay.
    db.set_nzb_retention_days(30);
    let members = db.unread_members(done_root).await.expect("query");
    assert!(
        db.delete_unread_download(done_root, &members, cutoff)
            .await
            .expect("delete")
    );
    assert_eq!(db.item(done[0].id).await.expect("query"), None);
    assert_eq!(db.item(replacement.id).await.expect("query"), None);
    assert_eq!(db.history_entry(done_job).await.expect("query"), None);
    assert!(db.item(cat.id).await.expect("query").is_some());
    assert!(db.blob(nzb).await.expect("query").is_some());
    db.set_nzb_retention_days(0);
    db.delete_item(cat.id).await.expect("delete");
}

/// What counts as outside the download history: history rows without a folder, folders
/// listed inside a listed folder, and a listed folder inside one that is not.
async fn outside_history(db: &Db) {
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let child = |parent: &Item, name: &str, kind: ItemKind| {
        let mut item = Item::child(parent, name, kind).expect("valid");
        item.created_at = 1;
        item
    };
    let dir = |parent: &Item, name: &str| child(parent, name, ItemKind::Directory);
    let file = |parent: &Item, name: &str| child(parent, name, ItemKind::NzbFile);
    let cat = dir(&content, "outside");
    let (never, listed, partly) = (dir(&cat, "never"), dir(&cat, "listed"), dir(&cat, "partly"));
    let (sub, inner) = (dir(&listed, "sub"), dir(&partly, "inner"));
    let (swept, stays) = (dir(&never, "empty"), dir(&sub, "empty"));
    let outside = [
        file(&cat, "loose.mkv"),
        file(&never, "a.mkv"),
        file(&partly, "a.mkv"),
    ];
    let mut new = file(&cat, "new.mkv");
    new.created_at = 2;
    let in_history = [
        file(&listed, "a.mkv"),
        file(&sub, "a.mkv"),
        file(&inner, "a.mkv"),
    ];
    let history: Vec<HistoryEntry> = [Some(listed.id), Some(sub.id), Some(inner.id), None]
        .into_iter()
        .map(|download_dir| HistoryEntry {
            download_dir,
            ..unread_entry(JobId::new(), cat.id, JobStatus::Completed, 1)
        })
        .collect();
    let mut items = vec![cat.clone(), never, listed, partly, sub, inner];
    items.extend([swept.clone(), stays.clone(), new]);
    items.extend(outside.iter().chain(&in_history).cloned());
    db.insert(&items, &[]).await.expect("insert");
    db.import_history(&history).await.expect("history");

    let mut found = db.files_outside_history(2).await.expect("query");
    found.retain(|i| i.path.starts_with("/content/outside/"));
    assert_eq!(found, outside);
    assert_eq!(db.delete_empty_dirs(2).await.expect("sweep"), 1);
    assert_eq!(db.item(swept.id).await.expect("query"), None);
    assert!(db.item(stays.id).await.expect("query").is_some());

    let jobs: Vec<JobId> = history.iter().map(|h| h.id).collect();
    db.delete_history(&jobs).await.expect("delete");
    db.delete_item(cat.id).await.expect("delete");
}

async fn unlinked(db: &Db) {
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "maint", ItemKind::Directory).expect("valid");
    let mut kept = Item::child(&cat, "kept", ItemKind::Directory).expect("valid");
    let mut loose = Item::child(&cat, "loose", ItemKind::Directory).expect("valid");
    let (kept_nzb, loose_nzb) = (BlobId::new(), BlobId::new());
    kept.nzb_blob = Some(kept_nzb);
    loose.nzb_blob = Some(loose_nzb);
    let kept_file = Item::child(&kept, "a.mkv", ItemKind::NzbFile).expect("valid");
    let loose_file = Item::child(&loose, "b.mkv", ItemKind::NzbFile).expect("valid");
    let mid = Item::child(&loose, "mid", ItemKind::Directory).expect("valid");
    let empty = Item::child(&mid, "sub", ItemKind::Directory).expect("valid");
    db.insert(
        &[
            cat.clone(),
            kept.clone(),
            loose.clone(),
            kept_file.clone(),
            loose_file.clone(),
            mid,
            empty.clone(),
        ],
        &[(kept_nzb, b"nzb"), (loose_nzb, b"nzb")],
    )
    .await
    .expect("insert");
    db.import_history(&[HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "kept.nzb".into(),
        job_name: "kept".into(),
        category: "maint".into(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(kept.id),
        nzb_blob: Some(kept_nzb),
        storage: None,
        indexer_name: None,
        external_id: None,
    }])
    .await
    .expect("history");
    let before = infinidysk_db::now_ms() + 1;
    let paths: Vec<String> = db
        .files_outside_history(before)
        .await
        .expect("query")
        .into_iter()
        .map(|i| i.path)
        .filter(|p| p.starts_with("/content/maint/"))
        .collect();
    assert_eq!(paths, std::slice::from_ref(&loose_file.path));
    let records = async || -> Vec<(ItemId, i64, i64)> {
        let mut rows: Vec<_> = db
            .unlinked_records()
            .await
            .expect("records")
            .into_iter()
            .map(|r| (r.id, r.first_seen_at, r.last_seen_at))
            .collect();
        rows.sort_unstable();
        rows
    };
    let both = [kept_file.id, loose_file.id];
    db.note_unlinked(&both, &[loose_file.id, kept_file.id, ItemId::new()], 100, 0)
        .await
        .expect("note");
    let mut expected = vec![(kept_file.id, 100, 100), (loose_file.id, 100, 100)];
    expected.sort_unstable();
    assert_eq!(records().await, expected, "a missing item gets no record");
    db.note_unlinked(&[loose_file.id], &[loose_file.id], 200, 50)
        .await
        .expect("note");
    assert_eq!(
        records().await,
        [(loose_file.id, 100, 200)],
        "a file no longer unlinked loses its record; one seen again keeps its first sighting"
    );
    db.note_unlinked(&[loose_file.id], &[loose_file.id], 300, 250)
        .await
        .expect("note");
    assert_eq!(
        records().await,
        [(loose_file.id, 300, 300)],
        "a record last seen too long ago starts over"
    );
    db.note_unlinked(&both, &[], 400, 250).await.expect("note");
    assert_eq!(
        records().await,
        [(loose_file.id, 300, 300)],
        "an unlinked file the run did not see keeps a fresh record"
    );
    db.note_unlinked(&both, &[], 400, i64::MAX)
        .await
        .expect("note");
    assert_eq!(
        records().await,
        [],
        "an unlinked file the run did not see loses a stale record"
    );
    db.note_unlinked(&[loose_file.id], &[loose_file.id], 300, 0)
        .await
        .expect("note");
    db.note_unlinked(&both, &both, before, 0)
        .await
        .expect("note");

    assert!(
        !db.delete_unlinked(kept_file.id, before, before)
            .await
            .expect("delete"),
        "history keeps a file whatever the cleanup saw"
    );
    assert!(
        !db.delete_unlinked(loose_file.id, before, 299)
            .await
            .expect("delete"),
        "a file first seen unlinked too recently stays"
    );
    assert!(
        !db.delete_unlinked(loose_file.id, before + 1, 300)
            .await
            .expect("delete"),
        "a file the deleting run did not see unlinked stays"
    );
    assert!(
        !db.delete_unlinked(loose_file.id, 0, 300)
            .await
            .expect("delete"),
        "files added after the run started stay"
    );
    assert!(
        db.delete_unlinked(loose_file.id, before, 300)
            .await
            .expect("delete")
    );
    assert!(
        !db.delete_unlinked(loose_file.id, before, 300)
            .await
            .expect("delete"),
        "a file already gone is not reported removed again"
    );
    assert_eq!(
        records().await,
        [(kept_file.id, before, before)],
        "a removed file's record goes with it"
    );
    assert_eq!(
        db.delete_empty_dirs(before).await.expect("sweep"),
        3,
        "sub, mid and the job folder"
    );
    assert_eq!(db.delete_empty_dirs(before).await.expect("sweep"), 0);
    assert_eq!(db.item(loose.id).await.expect("query"), None);
    assert!(db.item(kept.id).await.expect("query").is_some());
    assert!(db.item(cat.id).await.expect("query").is_some());
    assert_eq!(db.blob(loose_nzb).await.expect("query"), None);

    let folders: Vec<_> = (0..501)
        .map(|index| {
            let mut folder =
                Item::child(&cat, &format!("empty-{index}"), ItemKind::Directory).expect("valid");
            folder.created_at = 1;
            folder
        })
        .collect();
    db.insert(&folders, &[]).await.expect("insert");
    assert_eq!(
        db.delete_empty_dirs(before).await.expect("first batch"),
        500
    );
    assert_eq!(db.children(cat.id).await.expect("remaining").len(), 2);
    assert_eq!(db.delete_empty_dirs(before).await.expect("second batch"), 1);
    assert_eq!(db.delete_empty_dirs(before).await.expect("finished"), 0);
}

#[tokio::test]
async fn every_account_role_round_trips_and_an_unknown_value_is_corrupt() {
    use infinidysk_db::Role;
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    for (name, role, value) in [("reader", Role::ReadOnly, 1), ("family", Role::User, 2)] {
        assert_eq!(role as i16, value);
        assert!(db.create_user(name, "hash", role).await.expect("create"));
    }
    let roles: Vec<_> = db
        .accounts()
        .await
        .expect("accounts")
        .into_iter()
        .map(|(name, _, role)| (name, role))
        .collect();
    assert_eq!(
        roles,
        [
            ("family".to_owned(), Role::User),
            ("reader".to_owned(), Role::ReadOnly)
        ]
    );
    assert!(matches!(Role::try_from(3), Err(Error::Corrupt(_))));
    db.close().await;
}

#[tokio::test]
async fn mark_read_stamps_an_item_at_most_once_a_day() {
    const DAY_MS: i64 = 86_400_000;
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let file = Item::child(&content, "f.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(std::slice::from_ref(&file), &[])
        .await
        .expect("insert");
    let pool = sqlx::SqlitePool::connect(&url).await.expect("open");
    let stamp = || {
        sqlx::query_scalar::<_, Option<i64>>("SELECT last_read_at FROM items WHERE id = $1")
            .bind(file.id.0)
    };
    let set = |at: i64| {
        sqlx::query("UPDATE items SET last_read_at = $2 WHERE id = $1")
            .bind(file.id.0)
            .bind(at)
    };

    db.mark_read(file.id).await.expect("read");
    let first = stamp()
        .fetch_one(&pool)
        .await
        .expect("query")
        .expect("stamped");

    set(first - DAY_MS / 2).execute(&pool).await.expect("set");
    db.mark_read(file.id).await.expect("read");
    assert_eq!(
        stamp().fetch_one(&pool).await.expect("query"),
        Some(first - DAY_MS / 2),
        "written at most once a day"
    );

    set(first - 2 * DAY_MS).execute(&pool).await.expect("set");
    db.mark_read(file.id).await.expect("read");
    let third = stamp()
        .fetch_one(&pool)
        .await
        .expect("query")
        .expect("stamped");
    assert!(
        third > first - DAY_MS,
        "an older stamp is replaced: {third} vs {first}"
    );

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// An owner insert still in progress when cleanup checks the item keeps the item.
async fn adoption_during_cleanup_keeps_the_item(db: &Db, url: &str) {
    const RECORD: &str = "INSERT INTO arr_owners (instance_id, item_id, file_id, path, job_id) \
                          VALUES ($1, $2, $3, $4, $5) ON CONFLICT (instance_id, item_id) DO UPDATE \
                          SET file_id = excluded.file_id, path = excluded.path, job_id = excluded.job_id";
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let item = Item::child(&content, "adopted.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(std::slice::from_ref(&item), &[])
        .await
        .expect("insert");
    let arr = uuid::Uuid::now_v7();
    let id = item.id;
    let cleanup = |db: Db| tokio::spawn(async move { db.delete_unowned(id).await });
    let pause = std::time::Duration::from_millis(200);
    let deleted = if url.starts_with("sqlite:") {
        let raw = sqlx::SqlitePool::connect(url).await.expect("open");
        let mut tx = raw.begin().await.expect("begin");
        sqlx::query(RECORD)
            .bind(arr)
            .bind(id.0)
            .bind(Some(1_i64))
            .bind("/tv/adopted.mkv")
            .bind(None::<uuid::Uuid>)
            .execute(&mut *tx)
            .await
            .expect("record");
        let deleted = cleanup(db.clone());
        tokio::time::sleep(pause).await;
        tx.commit().await.expect("commit");
        let deleted = deleted.await.expect("join");
        raw.close().await;
        deleted
    } else {
        let raw = sqlx::PgPool::connect(url).await.expect("open");
        let mut tx = raw.begin().await.expect("begin");
        sqlx::query(RECORD)
            .bind(arr)
            .bind(id.0)
            .bind(Some(1_i64))
            .bind("/tv/adopted.mkv")
            .bind(None::<uuid::Uuid>)
            .execute(&mut *tx)
            .await
            .expect("record");
        let deleted = cleanup(db.clone());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' \
             AND query LIKE '%WHERE id IN (SELECT id FROM sub) ORDER BY id FOR UPDATE'",
        )
        .fetch_one(&raw)
        .await
        .expect("query")
            == 0
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "cleanup never waited on the item lock"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tx.commit().await.expect("commit");
        let deleted = deleted.await.expect("join");
        raw.close().await;
        deleted
    };
    assert!(
        !matches!(deleted, Ok(true)),
        "cleanup deleted an adopted item: {deleted:?}"
    );
    assert!(db.item(id).await.expect("query").is_some());
    assert_eq!(db.owner_instances(id).await.expect("query"), [arr]);
}

/// A job folder, a file in it, its health check and its history entry, all named with
/// upper-case letters beyond ASCII.
struct UnicodeNames {
    category: ItemId,
    file: ItemId,
    job: JobId,
}

async fn unicode_names(db: &Db) -> UnicodeNames {
    let content = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("seeded");
    let category = Item::child(&content, "fold", ItemKind::Directory).expect("valid");
    let dir = Item::child(&category, "Été Über", ItemKind::Directory).expect("valid");
    let file = Item::child(&dir, "ÉPISODE.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[category.clone(), dir.clone(), file.clone()], &[])
        .await
        .expect("insert");
    db.record_health_check(&HealthCheck {
        created_at: 9,
        item_id: file.id,
        path: file.path.clone(),
        result: HealthResult::Healthy,
        repair: Repair::None,
        message: None,
    })
    .await
    .expect("record");
    let job = JobId::new();
    db.add_history(
        &HistoryEntry {
            id: job,
            created_at: 9,
            file_name: "ÜBERSICHT.nzb".into(),
            job_name: "Été Über".into(),
            category: "fold".into(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: Some(dir.id),
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .expect("history");
    UnicodeNames {
        category: category.id,
        file: file.id,
        job,
    }
}

/// Searches find non-ASCII names whatever the case of the query, and a sibling that
/// differs only in case is taken, the same on both backends.
async fn unicode_names_match(db: &Db, names: &UnicodeNames) {
    for name in ["Été Über", "été über", "ÉTÉ ÜBER"] {
        assert!(
            db.has_child_named(names.category, name)
                .await
                .expect("query"),
            "{name}"
        );
    }
    assert!(
        !db.has_child_named(names.category, "Ete Uber")
            .await
            .expect("query")
    );
    assert!(
        !db.has_child_named(ItemId::CONTENT, "été über")
            .await
            .expect("query"),
        "only siblings count"
    );
    for search in ["ÉPISODE", "épisode", "ÉTÉ ÜB"] {
        let (rows, total) = db
            .files(&FileQuery {
                search: Some(search),
                files_only: true,
                limit: 10,
                ..FileQuery::default()
            })
            .await
            .expect("query");
        let ids: Vec<ItemId> = rows.into_iter().map(|r| r.item.id).collect();
        assert_eq!((ids, total), (vec![names.file], 1), "{search}");
    }
    for search in ["ÉPISODE", "épisode"] {
        let filter = HealthFilter {
            search: Some(search),
            result: None,
        };
        let checks = db.health_checks(filter, 10).await.expect("query");
        let ids: Vec<ItemId> = checks.into_iter().map(|(c, _)| c.item_id).collect();
        assert_eq!(ids, [names.file], "{search}");
    }
    for search in ["ÉTÉ", "été über", "übersicht"] {
        let q = HistoryQuery {
            search: Some(search),
            ..HistoryQuery::default()
        };
        assert_eq!(history_ids(db, q).await, (vec![names.job], 1), "{search}");
    }
}

/// Rows written before the folded columns existed are folded in Rust when the migration
/// adds them, so searches and sibling checks find them too.
#[tokio::test]
async fn names_written_before_the_folded_columns_are_folded_on_upgrade() {
    let path = temp_sqlite();
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let names = unicode_names(&db).await;
    db.close().await;
    let pool = sqlx::SqlitePool::connect(&url).await.expect("open");
    sqlx::raw_sql(
        "ALTER TABLE accounts DROP COLUMN totp_secret; ALTER TABLE accounts DROP COLUMN totp_enabled; \
         ALTER TABLE accounts DROP COLUMN totp_last_step; ALTER TABLE accounts DROP COLUMN totp_recovery; \
         ALTER TABLE accounts DROP COLUMN totp_epoch; \
         DROP TABLE play_cache; \
         DROP TABLE repair_bucket_history; DROP TABLE arr_link_holds; \
         DROP TABLE repair_bucket_inventory; DROP TABLE repair_bucket_recovery; DROP TABLE repair_bucket_sets; DROP TABLE repair_patch_copies; DROP TABLE repair_bucket; DROP TABLE watchlist_items; DROP TABLE watchlist_sources; DROP TABLE passkeys; DROP TABLE login_devices; DROP TABLE ip_blocks; DROP TABLE addon_tokens; ALTER TABLE watchdog_entries DROP COLUMN client_label; DROP TABLE feed_items; DROP TABLE nntp_tokens; DROP TABLE sab_forward_deletes; DROP TABLE sab_forwards; \
         ALTER TABLE history DROP COLUMN external_id; \
         DROP TABLE legacy_job_ids; DROP TABLE legacy_paths; \
         DROP TABLE replacement_reports; DROP TABLE replacement_deleted; \
         DROP TABLE replacement_imports; \
         DROP TABLE replacement_results; DROP TABLE replacement_media; \
         DROP TABLE replacement_attempts; ALTER TABLE search_reservations DROP COLUMN reservation_id; DROP TABLE unlinked_files; DROP INDEX items_health_work; \
         DROP INDEX items_parent_name_folded; DROP INDEX items_unfolded; \
         DROP INDEX history_unfolded; DROP INDEX health_checks_unfolded; \
         ALTER TABLE items DROP COLUMN name_folded; ALTER TABLE items DROP COLUMN path_folded; \
         ALTER TABLE history DROP COLUMN job_name_folded; \
         ALTER TABLE history DROP COLUMN file_name_folded; \
         ALTER TABLE health_checks DROP COLUMN path_folded; \
         ALTER TABLE items DROP COLUMN blocklist_arr; \
         ALTER TABLE items DROP COLUMN blocklist_since; \
         ALTER TABLE items DROP COLUMN repair_request; \
         ALTER TABLE items DROP COLUMN reset_repair_request; \
         DROP INDEX items_pinned; ALTER TABLE items DROP COLUMN pinned; \
         ALTER TABLE accounts DROP COLUMN role; \
         ALTER TABLE items DROP COLUMN last_read_at; \
         DROP INDEX items_user_action; \
         ALTER TABLE items DROP COLUMN user_action; \
         ALTER TABLE items DROP COLUMN user_action_at; \
         ALTER TABLE items DROP COLUMN unread_consent; \
         ALTER TABLE queue DROP COLUMN unread_consent; \
         ALTER TABLE queue DROP COLUMN waiting_par2_job; \
         ALTER TABLE library_files DROP COLUMN wrote_target; \
         DROP TABLE scrobble_accounts; DROP TABLE addon_usage; \
         DELETE FROM _sqlx_migrations WHERE version >= 23;",
    )
    .execute(&pool)
    .await
    .expect("old schema");
    pool.close().await;
    let db = Db::connect(&url).await.expect("upgrade");
    unicode_names_match(&db, &names).await;
    db.close().await;
    remove_set(&path);
}

/// An Arr with a new database numbers its files anew: what we know as file 8 is its file 5 now,
/// which we know another file by.
async fn reused_file_ids(db: &Db) {
    let root = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("root");
    let dir = Item::child(&root, "reused", ItemKind::Directory).expect("directory");
    let [first, second, pending] = ["a.mkv", "b.mkv", "p.mkv"]
        .map(|name| Item::child(&dir, name, ItemKind::NzbFile).expect("file"));
    let items = [dir.clone(), first.clone(), second.clone(), pending.clone()];
    db.insert(&items, &[]).await.expect("insert");
    let arr = Uuid::now_v7();
    for (item, id, path) in [
        (&first, 5, "/tv/a.mkv"),
        (&second, 8, "/tv/b.mkv"),
        (&pending, 9, "/tv/p.mkv"),
    ] {
        db.record_owner(arr, item.id, Some(id), path, None)
            .await
            .expect("record");
    }
    // A conversion still waits for this one.
    db.move_owner(arr, pending.id, Some(9), "/tv/p.mkv", "/tv/p.mkv", true)
        .await
        .expect("pending");
    let read = async |item: &Item| {
        let (_, owner) = db.item_owners(item.id).await.expect("owners").remove(0);
        owner
    };
    let at = async |item: &Item| {
        let owner = read(item).await;
        (owner.file_id, owner.path)
    };
    let forget = async |id, path: &str| {
        let path = path.to_owned();
        db.forget_owners(arr, &OwnedFile::File { id, path })
            .await
            .expect("forget")
    };

    // The id is one file's, the path another's.
    db.rename_owner(arr, Some(5), "/tv/b.mkv", "/tv/c.mkv")
        .await
        .expect("rename");
    assert_eq!(forget(5, "/tv/b.mkv").await, []);
    assert_eq!(at(&first).await, (Some(5), "/tv/a.mkv".to_owned()));
    assert_eq!(at(&second).await, (Some(8), "/tv/b.mkv".to_owned()));

    // A link proves which file it is. The owner recorded for that one loses the id.
    let refit = async |owner: &ArrOwner, id, path| {
        db.refit_owner(arr, owner, id, path).await.expect("refit")
    };
    let before = read(&second).await;
    assert!(refit(&before, 5, "/tv/a.mkv").await);
    assert_eq!(at(&second).await, (Some(5), "/tv/a.mkv".to_owned()));
    assert_eq!(at(&first).await, (None, "/tv/a.mkv".to_owned()));
    assert!(refit(&read(&first).await, 7, "/tv/c.mkv").await);
    // It changed since it was read, or a conversion waits: nobody loses anything.
    assert!(!refit(&before, 7, "/tv/c.mkv").await);
    assert!(!refit(&read(&pending).await, 7, "/tv/c.mkv").await);
    assert!(!refit(&read(&first).await, 9, "/tv/p.mkv").await);
    assert_eq!(at(&first).await, (Some(7), "/tv/c.mkv".to_owned()));
    assert_eq!(at(&pending).await, (Some(9), "/tv/p.mkv".to_owned()));

    // Its folder moved, which no event tells, and then it got another name.
    db.rename_owner(arr, Some(7), "/new/c.mkv", "/new/d.mkv")
        .await
        .expect("rename");
    assert_eq!(at(&first).await, (Some(7), "/new/d.mkv".to_owned()));

    assert_eq!(forget(5, "/tv/a.mkv").await, [second.id]);
    db.delete_item(dir.id).await.expect("clean up");
}

/// A verified link another instance's download claim blocks protects the file from
/// deletion without granting ownership; only a verified replacement retires the hold.
async fn shared_link(db: &Db) {
    let root = db
        .item(ItemId::CONTENT)
        .await
        .expect("query")
        .expect("root");
    let category = Item::child(&root, "shared", ItemKind::Directory).expect("category");
    let dir = Item::child(&category, "1", ItemKind::Directory).expect("directory");
    let file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("file");
    let other = Item::child(&dir, "b.mkv", ItemKind::NzbFile).expect("other file");
    db.insert(&[category, dir.clone(), file.clone(), other.clone()], &[])
        .await
        .expect("insert");
    let job = JobId::new();
    db.stamp_jobs(&[(dir.path.clone(), job)])
        .await
        .expect("stamp job");
    let (a, b) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    db.record_owner(a, file.id, Some(1), "/tv/a.mkv", Some(job))
        .await
        .expect("record owner");
    let path = "/library/a.strm";
    // Inventory finds the link without a download id. It cannot take over the job.
    assert!(
        !db.record_link_owner(b, &file, Some(2), path, None)
            .await
            .expect("check conflicting link")
    );
    assert_eq!(db.owners(b).await.expect("owners"), []);
    let owner = db
        .owners(a)
        .await
        .expect("owners")
        .pop()
        .expect("original owner");
    assert_eq!(
        db.forget_owner(a, &owner).await.expect("forget owner"),
        Some(file.id)
    );
    assert!(!db.delete_unowned(file.id).await.expect("try deletion"));
    assert_eq!(
        db.delete_unowned_exact(dir.id, true, None)
            .await
            .expect("try folder deletion"),
        UnownedDelete::Owned
    );
    assert_eq!(
        db.delete_unowned_exact(file.id, false, None)
            .await
            .expect("try exact deletion"),
        UnownedDelete::Owned
    );

    // Only a verified replacement may clear the hold at this path.
    assert!(
        !db.record_link_owner(b, &other, None, path, Some(JobId::new()))
            .await
            .expect("check wrong job")
    );
    assert!(!db.delete_unowned(file.id).await.expect("try deletion"));
    assert!(
        db.record_link_owner(b, &other, None, path, Some(job))
            .await
            .expect("record replacement")
    );
    assert!(
        db.delete_unowned(file.id)
            .await
            .expect("delete released file")
    );
    assert_eq!(
        db.owner_jobs(other.id).await.expect("owner jobs"),
        [(b, job)]
    );
    let owner = db
        .owners(b)
        .await
        .expect("owners")
        .pop()
        .expect("replacement owner");
    assert_eq!(
        db.forget_owner(b, &owner)
            .await
            .expect("forget replacement owner"),
        Some(other.id)
    );
    assert!(
        db.delete_unowned(other.id)
            .await
            .expect("delete replacement")
    );
}

#[tokio::test]
async fn sqlite_storage_round_trips() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    exercise(&db).await;
    play_cache(&db).await;
    sab_forwards(&db).await;
    shared_link(&db).await;
    reused_file_ids(&db).await;
    adoption_during_cleanup_keeps_the_item(&db, &url).await;
    let names = unicode_names(&db).await;
    unicode_names_match(&db, &names).await;
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn pausing_writes_waits_for_permits_and_holds_new_ones() {
    use std::time::Duration;
    use tokio::time::timeout;
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let wait = Duration::from_millis(50);
    let permit = db.write_permit().await;
    let pause = db.pause_writes();
    tokio::pin!(pause);
    assert!(
        timeout(wait, &mut pause).await.is_err(),
        "a permit holds the pause back"
    );
    drop(permit);
    let paused = timeout(wait, pause)
        .await
        .expect("pauses once the permit drops");
    let clone = db.clone();
    assert!(
        timeout(wait, clone.write_permit()).await.is_err(),
        "the pause holds new permits back, on clones too"
    );
    drop(paused);
    timeout(wait, db.write_permit())
        .await
        .expect("permits resume");
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn a_database_from_another_build_is_refused() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    Db::connect(&url).await.expect("connect").close().await;
    let pool = sqlx::SqlitePool::connect(&url).await.expect("open");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (999, 'unknown', TRUE, X'00', 0)",
    )
    .execute(&pool)
    .await
    .expect("insert");
    pool.close().await;
    assert!(matches!(
        Db::connect(&url).await,
        Err(infinidysk_db::Error::OtherSchema(_))
    ));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// Runs when `INFINIDYSK_TEST_POSTGRES_URL` points at a server whose user may create databases.
#[tokio::test]
async fn postgres_storage_round_trips() {
    let Ok(admin_url) = std::env::var("INFINIDYSK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: INFINIDYSK_TEST_POSTGRES_URL is not set");
        return;
    };
    let name = format!("infinidysk_test_{}", ItemId::new().0.simple());
    let admin = sqlx::PgPool::connect(&admin_url)
        .await
        .expect("connect admin");
    let create = sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"));
    sqlx::query(create).execute(&admin).await.expect("create");
    let (base, _) = admin_url.rsplit_once('/').expect("url has a database path");

    let url = format!("{base}/{name}");
    let db = Db::connect(&url).await.expect("connect");
    exercise(&db).await;
    play_cache(&db).await;
    sab_forwards(&db).await;
    indexer_direct_plays(&db).await;
    shared_link(&db).await;
    reused_file_ids(&db).await;
    adoption_during_cleanup_keeps_the_item(&db, &url).await;
    let names = unicode_names(&db).await;
    unicode_names_match(&db, &names).await;
    db.close().await;
    let drop = sqlx::AssertSqlSafe(format!("DROP DATABASE {name}"));
    sqlx::query(drop).execute(&admin).await.expect("drop");
}

/// A probe write that waits on an uncommitted delete of its item is a no-op once the
/// delete commits and lands once it rolls back. Needs `INFINIDYSK_TEST_POSTGRES_URL`.
#[tokio::test]
async fn postgres_probe_writes_race_item_deletes() {
    use std::time::Duration;
    let Ok(admin_url) = std::env::var("INFINIDYSK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: INFINIDYSK_TEST_POSTGRES_URL is not set");
        return;
    };
    let name = format!("infinidysk_test_{}", ItemId::new().0.simple());
    let admin = sqlx::PgPool::connect(&admin_url)
        .await
        .expect("connect admin");
    let create = sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"));
    sqlx::query(create).execute(&admin).await.expect("create");
    let (base, _) = admin_url.rsplit_once('/').expect("url has a database path");
    let url = format!("{base}/{name}");
    let db = Db::connect(&url).await.expect("connect");
    let raw = sqlx::PgPool::connect(&url).await.expect("connect raw");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let dir = Item::child(&content, "race", ItemKind::Directory).expect("valid");
    let keep = Item::child(&dir, "keep.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[dir.clone(), keep], &[]).await.expect("insert");
    let defect = Defect {
        offset: 8,
        size: 4,
        seen_at: 9,
        source: -1,
    };

    for (n, (structural, commit)) in [(false, true), (false, false), (true, true), (true, false)]
        .into_iter()
        .enumerate()
    {
        let case = format!("structural={structural} commit={commit}");
        let file = Item::child(&dir, &format!("{n}.mkv"), ItemKind::NzbFile).expect("valid");
        db.insert(std::slice::from_ref(&file), &[])
            .await
            .expect("insert");

        let mut a = raw.begin().await.expect("begin");
        let a_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *a)
            .await
            .expect("pid");
        sqlx::query("DELETE FROM items WHERE id = $1")
            .bind(file.id.0)
            .execute(&mut *a)
            .await
            .expect("delete");

        let b_db = db.clone();
        let id = file.id;
        let b = tokio::spawn(async move {
            if structural {
                b_db.set_structural(id, Some(&defect), true)
                    .await
                    .map(|()| true)
            } else {
                b_db.request_media_probe(id, 7).await
            }
        });

        let blocked = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                       WHERE datname = current_database() \
                       AND query LIKE 'INSERT INTO media_probes%' \
                       AND pg_blocking_pids(pid) @> ARRAY[$1::int])";
        let waited = tokio::time::timeout(Duration::from_secs(10), async {
            while !sqlx::query_scalar::<_, bool>(blocked)
                .bind(a_pid)
                .fetch_one(&raw)
                .await
                .expect("observe")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "{case}: the write waits on the delete");

        if commit {
            a.commit().await.expect("commit");
        } else {
            a.rollback().await.expect("rollback");
        }
        let accepted = tokio::time::timeout(Duration::from_secs(10), b)
            .await
            .expect("the write finishes")
            .expect("join")
            .unwrap_or_else(|e| panic!("{case}: {e}"));

        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_probes WHERE item_id = $1")
            .bind(file.id.0)
            .fetch_one(&raw)
            .await
            .expect("count");
        let probe = db.media_probe(file.id).await.expect("query");
        if commit {
            assert!(db.item(file.id).await.expect("query").is_none(), "{case}");
            assert_eq!(rows, 0, "{case}: nothing is left behind");
            if !structural {
                assert!(!accepted, "{case}");
            }
        } else if structural {
            assert_eq!(
                (probe.defect, probe.structural_hold),
                (Some(defect), true),
                "{case}"
            );
        } else {
            assert!(accepted, "{case}");
            assert_eq!(probe.requested_at, Some(7), "{case}");
        }
    }

    raw.close().await;
    db.close().await;
    let drop = sqlx::AssertSqlSafe(format!("DROP DATABASE {name}"));
    sqlx::query(drop).execute(&admin).await.expect("drop");
}

/// The cleanup never waits on a busy file or folder row: it leaves the file for the next
/// run. A pending history insert on the download folder keeps the file; once rolled back,
/// the file goes. A delete holding the last file of a job and then removing the emptied job
/// folder does not deadlock with it. Needs `INFINIDYSK_TEST_POSTGRES_URL`.
#[tokio::test]
async fn postgres_unlinked_deletes_skip_busy_rows() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    let Ok(admin_url) = std::env::var("INFINIDYSK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: INFINIDYSK_TEST_POSTGRES_URL is not set");
        return;
    };
    let name = format!("infinidysk_test_{}", ItemId::new().0.simple());
    let admin = sqlx::PgPool::connect(&admin_url)
        .await
        .expect("connect admin");
    let create = sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"));
    sqlx::query(create).execute(&admin).await.expect("create");
    let (base, _) = admin_url.rsplit_once('/').expect("url has a database path");
    let url = format!("{base}/{name}");
    let db = Db::connect(&url).await.expect("connect");
    let raw = sqlx::PgPool::connect(&url).await.expect("connect raw");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "race", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&cat), &[])
        .await
        .expect("insert");

    for commit in [true, false] {
        // The file sits one folder below the download folder history names.
        let job = Item::child(&cat, &format!("job-{commit}"), ItemKind::Directory).expect("valid");
        let sub = Item::child(&job, "sub", ItemKind::Directory).expect("valid");
        let file = Item::child(&sub, "a.mkv", ItemKind::NzbFile).expect("valid");
        let keep = Item::child(&sub, "b.mkv", ItemKind::NzbFile).expect("valid");
        db.insert(&[job.clone(), sub, file.clone(), keep], &[])
            .await
            .expect("insert");
        let before = infinidysk_db::now_ms() + 1;
        db.note_unlinked(&[file.id], &[file.id], before, 0)
            .await
            .expect("note");

        let mut a = raw.begin().await.expect("begin");
        sqlx::query(
            "INSERT INTO history (id, created_at, file_name, job_name, category, status, \
             total_bytes, download_seconds, download_dir) \
             VALUES ($1, 1, 'job.nzb', 'job', 'race', 1, 1, 1, $2)",
        )
        .bind(JobId::new().0)
        .bind(job.id.0)
        .execute(&mut *a)
        .await
        .expect("history");
        let deleted = tokio::time::timeout(WAIT, db.delete_unlinked(file.id, before, before))
            .await
            .expect("the cleanup does not wait on the history")
            .expect("delete");
        assert!(!deleted, "commit={commit}: pending history keeps the file");

        if commit {
            a.commit().await.expect("commit");
        } else {
            a.rollback().await.expect("rollback");
        }
        let deleted = db
            .delete_unlinked(file.id, before, before)
            .await
            .expect("delete");
        assert_eq!(deleted, !commit, "commit={commit}");
        assert_eq!(
            db.item(file.id).await.expect("query").is_some(),
            commit,
            "commit={commit}"
        );
    }

    // Another delete holds the last file of a job and then removes the job folder it
    // empties. A cleanup that locked the folder and waited on the file would deadlock it.
    let job = Item::child(&cat, "job-last", ItemKind::Directory).expect("valid");
    let file = Item::child(&job, "only.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[job.clone(), file.clone()], &[])
        .await
        .expect("insert");
    let before = infinidysk_db::now_ms() + 1;
    db.note_unlinked(&[file.id], &[file.id], before, 0)
        .await
        .expect("note");
    let mut a = raw.begin().await.expect("begin");
    sqlx::query("SELECT 1 FROM items WHERE id = $1 FOR UPDATE")
        .bind(file.id.0)
        .execute(&mut *a)
        .await
        .expect("lock file");
    let deleted = tokio::time::timeout(WAIT, db.delete_unlinked(file.id, before, before))
        .await
        .expect("the cleanup does not wait on the file")
        .expect("delete");
    assert!(!deleted, "a busy file stays for the next run");
    sqlx::query("DELETE FROM items WHERE id = $1")
        .bind(job.id.0)
        .execute(&mut *a)
        .await
        .expect("the other delete removes the job folder");
    a.commit().await.expect("commit");
    assert!(db.item(job.id).await.expect("query").is_none());

    raw.close().await;
    db.close().await;
    let drop = sqlx::AssertSqlSafe(format!("DROP DATABASE {name}"));
    sqlx::query(drop).execute(&admin).await.expect("drop");
}

fn temp_sqlite() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()))
}

fn remove_set(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// Runs `op` while another connection holds an uncommitted write, then commits it.
/// A cleanup that reads in a deferred transaction fails here with code 517.
async fn under_contention<T: Send + 'static>(
    url: &str,
    op: impl Future<Output = Result<T, infinidysk_db::Error>> + Send + 'static,
) -> T {
    let raw = sqlx::SqlitePool::connect(url).await.expect("open");
    sqlx::query("CREATE TABLE IF NOT EXISTS contention (x INTEGER)")
        .execute(&raw)
        .await
        .expect("create");
    let mut tx = raw.begin().await.expect("begin");
    sqlx::query("INSERT INTO contention VALUES (1)")
        .execute(&mut *tx)
        .await
        .expect("write");
    let op = tokio::spawn(op);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    tx.commit().await.expect("commit");
    let out = op
        .await
        .expect("join")
        .expect("cleanup survives the other writer");
    raw.close().await;
    out
}

#[tokio::test]
async fn cleanup_survives_a_concurrent_sqlite_writer() {
    let path = temp_sqlite();
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "contention", ItemKind::Directory).expect("valid");
    let job = Item::child(&cat, "job", ItemKind::Directory).expect("valid");
    let file = Item::child(&job, "a.mkv", ItemKind::NzbFile).expect("valid");
    let folder = Item::child(&cat, "nofiles", ItemKind::Directory).expect("valid");
    let unowned = Item::child(&content, "unowned.mkv", ItemKind::NzbFile).expect("valid");
    let empty = Item::child(&cat, "empty", ItemKind::Directory).expect("valid");
    db.insert(
        &[
            cat,
            job,
            file.clone(),
            folder.clone(),
            unowned.clone(),
            empty,
        ],
        &[],
    )
    .await
    .expect("insert");
    let before = infinidysk_db::now_ms() + 1;
    db.note_unlinked(&[file.id], &[file.id], before, 0)
        .await
        .expect("note");

    let d = db.clone();
    assert!(under_contention(&url, async move { d.delete_unowned(unowned.id).await }).await);
    let d = db.clone();
    assert!(under_contention(&url, async move { d.delete_without_files(folder.id).await }).await);
    let d = db.clone();
    assert!(
        under_contention(&url, async move {
            d.delete_unlinked(file.id, before, before).await
        })
        .await
    );
    let d = db.clone();
    assert!(under_contention(&url, async move { d.delete_empty_dirs(before).await }).await >= 1);

    db.close().await;
    remove_set(&path);
}

#[tokio::test]
async fn backup_into_copies_a_consistent_database() {
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let dir = Item::child(&content, "job", ItemKind::Directory).expect("valid");
    let file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).expect("valid");
    db.insert(&[dir, file], &[]).await.expect("insert");
    db.write_config(&[("backup.test", "\"kept\"")], &[])
        .await
        .expect("config");
    let copy = temp_sqlite();
    db.backup_into(&copy, || false).await.expect("backup");
    let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("open");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM items")
        .fetch_one(&pool)
        .await
        .expect("count");
    pool.close().await;
    let copied = sqlx::SqlitePool::connect(&format!("sqlite:{}", copy.display()))
        .await
        .expect("open copy");
    let kept: Option<String> =
        sqlx::query_scalar("SELECT value FROM config WHERE key = 'backup.test'")
            .fetch_optional(&copied)
            .await
            .expect("config row");
    copied.close().await;
    assert_eq!(kept.as_deref(), Some("\"kept\""));
    let check = infinidysk_db::check_file(&copy, || false)
        .await
        .expect("check");
    assert_eq!(check.incompatible, None);
    assert!(check.problems.is_empty(), "{:?}", check.problems);
    assert_eq!(check.items, u64::try_from(count).expect("positive"));
    assert_eq!(check.schema_version, infinidysk_db::latest_sqlite_schema());
    db.close().await;
    remove_set(&path);
    remove_set(&copy);
}

#[tokio::test]
async fn backup_into_stops_when_asked() {
    let path = temp_sqlite();
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let pool = sqlx::SqlitePool::connect(&url).await.expect("open");
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50000) \
         INSERT INTO config (key, value) SELECT 'k' || i, 'v' FROM n",
    )
    .execute(&pool)
    .await
    .expect("seed");
    pool.close().await;
    let copy = temp_sqlite();
    assert!(matches!(
        db.backup_into(&copy, || true).await,
        Err(Error::Interrupted)
    ));
    db.close().await;
    remove_set(&path);
    remove_set(&copy);
}

#[tokio::test]
async fn check_file_refuses_a_newer_database() {
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let copy = temp_sqlite();
    db.backup_into(&copy, || false).await.expect("backup");
    db.close().await;
    let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}", copy.display()))
        .await
        .expect("open");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES ($1, 'next', TRUE, X'00', 0)",
    )
    .bind(infinidysk_db::latest_sqlite_schema() + 1)
    .execute(&pool)
    .await
    .expect("insert");
    pool.close().await;
    let check = infinidysk_db::check_file(&copy, || false)
        .await
        .expect("check");
    assert!(
        check
            .incompatible
            .as_deref()
            .is_some_and(|w| w.contains("newer")),
        "{check:?}"
    );
    remove_set(&path);
    remove_set(&copy);
}

#[tokio::test]
async fn check_file_refuses_an_unfinished_migration() {
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let copy = temp_sqlite();
    db.backup_into(&copy, || false).await.expect("backup");
    db.close().await;
    let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}", copy.display()))
        .await
        .expect("open");
    sqlx::query("UPDATE _sqlx_migrations SET success = FALSE WHERE version = $1")
        .bind(infinidysk_db::latest_sqlite_schema())
        .execute(&pool)
        .await
        .expect("update");
    pool.close().await;
    let check = infinidysk_db::check_file(&copy, || false)
        .await
        .expect("check");
    assert!(
        check
            .incompatible
            .as_deref()
            .is_some_and(|w| w.contains("did not finish")),
        "{check:?}"
    );
    remove_set(&path);
    remove_set(&copy);
}

#[tokio::test]
async fn check_file_names_a_1x_database() {
    let path = temp_sqlite();
    let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("open");
    sqlx::query(r#"CREATE TABLE "__EFMigrationsHistory" (x)"#)
        .execute(&pool)
        .await
        .expect("create");
    pool.close().await;
    let check = infinidysk_db::check_file(&path, || false)
        .await
        .expect("check");
    assert!(
        check
            .incompatible
            .as_deref()
            .is_some_and(|w| w.contains("1.x")),
        "{check:?}"
    );
    std::fs::write(&path, vec![7u8; 8192]).expect("write");
    let check = infinidysk_db::check_file(&path, || false)
        .await
        .expect("check");
    assert!(check.incompatible.is_some(), "{check:?}");
    remove_set(&path);
}

#[tokio::test]
async fn due_repairs_run_before_new_checks_and_later_work_waits_in_the_schedule() {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let root = db
        .item(ItemId::CONTENT)
        .await
        .expect("root")
        .expect("content");
    let names = [
        "unchecked.mkv",
        "repair.mkv",
        "hidden.mkv",
        "requested.mkv",
        "playback.mkv",
        "later.mkv",
        "postponed.mkv",
        "confirm.mkv",
        "later-confirm.mkv",
    ];
    let mut files = Vec::new();
    let mut blobs = Vec::new();
    for name in names {
        let mut file = Item::child(&root, name, ItemKind::NzbFile).expect("file");
        let blob = BlobId::new();
        file.meta_blob = Some(blob);
        files.push(file);
        blobs.push((blob, b"metadata".as_slice()));
    }
    files[1].release_date = Some(i64::MAX);
    db.insert(&files, &blobs).await.expect("insert");

    // All files are unchecked with no due date. The newest posting wins.
    let first = db.due_health_work(10, true, 1).await.expect("unchecked");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0.id, files[1].id);
    for (index, state, next_check, reason) in [
        (1, HealthState::Repairing, 1, Recheck::None),
        (2, HealthState::Hidden, 2, Recheck::None),
        (3, HealthState::Healthy, 1, Recheck::User),
        (4, HealthState::Suspect, 1, Recheck::Playback),
        (5, HealthState::Hidden, 1_000, Recheck::None),
        (6, HealthState::Unchecked, 2_000, Recheck::None),
        (7, HealthState::Suspect, 10, Recheck::None),
        (8, HealthState::Suspect, 11, Recheck::None),
    ] {
        let status = HealthStatus {
            state,
            next_check: Some(next_check),
            ..HealthStatus::default()
        };
        db.set_health(files[index].id, &status, Recheck::None)
            .await
            .expect("state");
        db.request_recheck(files[index].id, reason)
            .await
            .expect("recheck");
    }
    let ids = |work: Vec<(Item, HealthStatus)>| {
        work.into_iter()
            .map(|(item, _)| item.id)
            .collect::<Vec<_>>()
    };

    let due = ids(db.due_health_work(10, true, 10).await.expect("due"));
    let schedule = ids(db.health_schedule(10, true, 10).await.expect("schedule"));
    let next = ids(db.due_health_work(10, true, 1).await.expect("next"));

    assert_eq!(due, [4, 1, 2, 7, 0, 3].map(|index| files[index].id));
    assert_eq!(next, &due[..1]);
    assert_eq!(
        schedule,
        [4, 1, 2, 7, 0, 3, 8, 5, 6].map(|index| files[index].id)
    );
}

/// A removal that fails after its history row went keeps both the folder and the row.
#[tokio::test]
async fn unread_delete_is_atomic() {
    let path = temp_sqlite();
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "Unread", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&cat), &[])
        .await
        .expect("insert");
    let items = unread_tree(&cat, "job", 10, false);
    let job = JobId::new();
    db.add_history(
        &unread_entry(job, items[0].id, JobStatus::Completed, 20),
        &items,
        &[],
    )
    .await
    .expect("history");
    let raw = sqlx::SqlitePool::connect(&url).await.expect("open");
    sqlx::query(
        "CREATE TRIGGER failing BEFORE DELETE ON items WHEN OLD.name = 'job' \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(&raw)
    .await
    .expect("trigger");
    raw.close().await;

    let root = db
        .unread_roots(1_000)
        .await
        .expect("query")
        .into_iter()
        .find(|r| r.dir == items[0].id)
        .expect("listed");
    let members = db.unread_members(&root).await.expect("query");
    let error = db
        .delete_unread_download(&root, &members, 1_000)
        .await
        .expect_err("the folder delete fails");
    assert!(
        error.to_string().contains("injected"),
        "failed at the folder delete, not before it: {error}"
    );
    assert!(db.item(items[0].id).await.expect("query").is_some());
    assert!(db.item(items[1].id).await.expect("query").is_some());
    assert_eq!(
        db.history_entry(job)
            .await
            .expect("query")
            .map(|h| h.status),
        Some(JobStatus::Completed)
    );
    db.close().await;
    remove_set(&path);
}

/// The end of a repair commits with its history row: when the row cannot be written, the
/// file stays repairing and its attempt open, so the retry continues it without a new
/// charge.
#[tokio::test]
async fn indexer_scores_aggregates_history_by_indexer_since_a_cutoff() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let entry =
        |created_at: i64, status: JobStatus, bytes: u64, seconds: i32, indexer: Option<&str>| {
            HistoryEntry {
                id: JobId::new(),
                created_at,
                file_name: "job.nzb".into(),
                job_name: "job".into(),
                category: "tv".into(),
                status,
                total_bytes: bytes,
                download_seconds: seconds,
                fail_message: None,
                download_dir: None,
                nzb_blob: None,
                storage: None,
                indexer_name: indexer.map(str::to_owned),
                external_id: None,
            }
        };
    db.add_history(
        &entry(500, JobStatus::Completed, 999, 99, Some("alpha")),
        &[],
        &[],
    )
    .await
    .expect("history");
    db.add_history(
        &entry(1_000, JobStatus::Completed, 100, 10, Some("alpha")),
        &[],
        &[],
    )
    .await
    .expect("history");
    db.add_history(
        &entry(1_000, JobStatus::Completed, 1_000, 1_000, None),
        &[],
        &[],
    )
    .await
    .expect("history");
    db.add_history(
        &entry(2_000, JobStatus::Completed, 300, 30, Some("alpha")),
        &[],
        &[],
    )
    .await
    .expect("history");
    db.add_history(
        &entry(1_500, JobStatus::Failed, 50, 0, Some("beta")),
        &[],
        &[],
    )
    .await
    .expect("history");

    let scores = db.indexer_scores(1_000).await.expect("scores");
    assert_eq!(
        scores,
        [
            infinidysk_db::IndexerScore {
                name: "alpha".into(),
                completed: 2,
                failed: 0,
                bytes_completed: 400,
                completed_seconds: 40,
                direct_plays: 0,
            },
            infinidysk_db::IndexerScore {
                name: "beta".into(),
                completed: 0,
                failed: 1,
                bytes_completed: 0,
                completed_seconds: 0,
                direct_plays: 0,
            },
        ],
        "old and indexer-less rows are excluded; most active first"
    );

    let scores = db.indexer_scores(0).await.expect("scores");
    assert_eq!(scores[0].completed, 3, "the cutoff includes the old row");
}

/// A direct play leaves no history row, only a streamed watchdog attempt: the scoreboard
/// counts it per indexer, once per click, next to the downloads and never as one.
#[tokio::test]
async fn indexer_scores_count_direct_plays_from_the_watchdog_trail() {
    let db = Db::connect("sqlite::memory:").await.expect("connect");
    indexer_direct_plays(&db).await;
}

/// The scoreboard over `db`, which must hold no indexer activity yet; both backends run it.
async fn indexer_direct_plays(db: &Db) {
    use infinidysk_db::watchdog::{NewWatchdogEntry, WatchdogOutcome};

    let attempt = |click: &str, at: i64, indexer: &str, result: WatchdogOutcome| NewWatchdogEntry {
        click_id: click.into(),
        attempted_at: at,
        content_type: "movie".into(),
        requested_title: "requested".into(),
        candidate_title: "candidate".into(),
        indexer_name: indexer.into(),
        size: 1_000,
        rank_index: 0,
        result,
        fail_reason: None,
        duration_ms: 1,
        is_winner: result == WatchdogOutcome::Streamed,
        provider_host: None,
        queue_item_id: None,
        content_group_key: None,
        client_label: None,
    };
    for entry in [
        attempt("old", 500, "alpha", WatchdogOutcome::Streamed),
        attempt("one", 1_000, "alpha", WatchdogOutcome::Streamed),
        // A stall swapped this click to another release of the same indexer.
        attempt("two", 2_000, "beta", WatchdogOutcome::Streamed),
        attempt("two", 2_001, "beta", WatchdogOutcome::Streamed),
        attempt("three", 3_000, "beta", WatchdogOutcome::Streamed),
        // Not direct plays: a dead candidate and a click the queue served.
        attempt("three", 3_000, "alpha", WatchdogOutcome::PreVerifyDead),
        attempt("four", 4_000, "alpha", WatchdogOutcome::QueueCompleted),
        attempt("five", 5_000, "", WatchdogOutcome::Streamed),
    ] {
        db.watchdog_record(&entry).await.expect("watchdog");
    }
    db.add_history(
        &HistoryEntry {
            id: JobId::new(),
            created_at: 1_000,
            file_name: "job.nzb".into(),
            job_name: "job".into(),
            category: "tv".into(),
            status: JobStatus::Failed,
            total_bytes: 10,
            download_seconds: 1,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: Some("beta".into()),
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .expect("history");

    let score = |name: &str, failed: u64, direct_plays: u64| infinidysk_db::IndexerScore {
        name: name.into(),
        completed: 0,
        failed,
        bytes_completed: 0,
        completed_seconds: 0,
        direct_plays,
    };
    assert_eq!(
        db.indexer_scores(1_000).await.expect("scores"),
        [score("beta", 1, 2), score("alpha", 0, 1)],
        "direct plays count as activity and list an indexer without downloads"
    );
}

#[tokio::test]
async fn queue_play_link_roundtrips_the_content_group_and_item_job() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let job = QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "release.nzb".into(),
        job_name: "release".into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 0,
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
    db.enqueue(&job, b"nzb").await.unwrap();
    assert_eq!(db.queue_content_group(job.id).await.unwrap(), None);
    assert!(db.queue_play_link(job.id).await.unwrap().is_none());
    db.set_queue_content_group(job.id, Some("movie:tt0000001"))
        .await
        .unwrap();
    assert_eq!(
        db.queue_content_group(job.id).await.unwrap().as_deref(),
        Some("movie:tt0000001")
    );
    let link = db.queue_play_link(job.id).await.unwrap().unwrap();
    assert_eq!(link.file_name, "release.nzb");
    assert_eq!(link.content_group_key, "movie:tt0000001");

    // An item imported with the job links back to it (#61 failover linkage).
    let mut dir = Item::child(&content, "release", ItemKind::Directory).unwrap();
    dir.nzb_blob = Some(job.nzb_blob);
    let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).unwrap();
    file.nzb_blob = Some(job.nzb_blob);
    file.size = Some(1);
    let meta = BlobId::new();
    file.meta_blob = Some(meta);
    let history = HistoryEntry {
        id: job.id,
        created_at: 2,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.finish_job(&history, &[dir, file.clone()], &[(meta, b"meta")], &[], &[])
        .await
        .unwrap();
    assert_eq!(db.item_job(file.id).await.unwrap(), Some(job.id));
    assert_eq!(db.item_job(ItemId::new()).await.unwrap(), None);

    // A second click can find a job the worker finishes just then: the group still lands.
    db.set_queue_content_group(job.id, Some("movie:tt0000002"))
        .await
        .unwrap();
    let link = db.queue_play_link(job.id).await.unwrap().unwrap();
    assert_eq!(link.content_group_key, "movie:tt0000002");
}
/// The end of a repair commits with its history row: when the row cannot be written, the
/// file stays repairing and its attempt open, so the retry continues it without a new
/// charge.
#[tokio::test]
async fn a_failed_repair_end_leaves_the_repair_as_it_was() {
    use infinidysk_db::replacements::Admission;
    let path = temp_sqlite();
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    let arr = uuid::Uuid::now_v7();
    let file = requested_file(&db, "failing.mkv", arr, 1_000).await;
    let (_, read) = db.health(file.id).await.expect("query").expect("file");
    let repairing = HealthStatus {
        state: HealthState::Repairing,
        ..read
    };
    db.set_health(file.id, &repairing, Recheck::None)
        .await
        .expect("repairing");
    let raw = sqlx::SqlitePool::connect(&url).await.expect("open");
    sqlx::query(
        "CREATE TRIGGER failing BEFORE INSERT ON health_checks \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(&raw)
    .await
    .expect("trigger");
    raw.close().await;
    let given_up = HealthStatus {
        state: HealthState::ActionNeeded,
        ..repairing
    };
    let check = HealthCheck {
        created_at: 1_001,
        item_id: file.id,
        path: file.path.clone(),
        result: HealthResult::Missing,
        repair: Repair::ActionNeeded,
        message: None,
    };
    db.finish_health(
        file.id,
        &given_up,
        Recheck::None,
        Recheck::None,
        Finish {
            check: Some(&check),
            ends_repair: true,
            ..Finish::default()
        },
    )
    .await
    .expect_err("the history row fails");
    let (_, after) = db.health(file.id).await.expect("query").expect("file");
    assert_eq!(after.state, HealthState::Repairing);
    assert!(
        matches!(
            db.begin_replacement(file.id, "/q", arr, "episode", &[31], false, 1_002)
                .await
                .expect("begin"),
            Admission::Allowed { new: false, .. }
        ),
        "the attempt is still open"
    );
    db.close().await;
    remove_set(&path);
}

/// A click resolves a release re-imported under another name through its play content
/// group, not just through the file name (#388).
#[tokio::test]
async fn completed_history_and_the_in_flight_queue_match_a_content_group() {
    let db = Db::connect("sqlite::memory:").await.expect("connect");
    let entry = |created_at: i64, file_name: &str| QueueEntry {
        id: JobId::new(),
        created_at,
        file_name: file_name.into(),
        job_name: file_name.trim_end_matches(".nzb").into(),
        category: "movie".into(),
        priority: 0,
        post_processing: 0,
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
    let key = "movie:tt0000001".to_owned();

    // A finished job keeps the content group its queue row was committed for.
    let finished = entry(1, "first.nzb");
    db.enqueue(&finished, b"nzb").await.expect("enqueue");
    db.set_queue_content_group(finished.id, Some(&key))
        .await
        .expect("content group");
    db.add_history(
        &HistoryEntry {
            id: finished.id,
            created_at: 2,
            file_name: finished.file_name.clone(),
            job_name: finished.job_name.clone(),
            category: finished.category.clone(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .expect("history");

    // The redirect a renamed release used to miss.
    assert_eq!(
        db.completed_history_by_file_names(&["renamed.nzb".to_owned()], None, &[])
            .await
            .expect("by name")
            .len(),
        0
    );
    let found = db
        .completed_history_by_content_group(std::slice::from_ref(&key), None, &[])
        .await
        .expect("by group");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, finished.id);
    assert_eq!(
        db.completed_history_by_content_group(&["movie:tt0000002".to_owned()], None, &[])
            .await
            .expect("other group")
            .len(),
        0
    );
    // A history id the negative cache marked broken stays hidden.
    let broken = vec![finished.id.0.as_simple().to_string()];
    assert_eq!(
        db.completed_history_by_content_group(std::slice::from_ref(&key), None, &broken)
            .await
            .expect("broken")
            .len(),
        0
    );

    // A job still in flight is found by its content group as well, newest first.
    let in_flight = entry(5, "other.nzb");
    db.enqueue(&in_flight, b"nzb").await.expect("enqueue");
    db.set_queue_content_group(in_flight.id, Some(&key))
        .await
        .expect("content group");
    assert_eq!(
        db.in_flight_queue(&["renamed.nzb".to_owned()], std::slice::from_ref(&key))
            .await
            .expect("in flight"),
        Some(infinidysk_db::play::InFlight {
            id: in_flight.id,
            same_release: false
        })
    );
    // The same job asked for by its own file name is the same release.
    assert_eq!(
        db.in_flight_queue(&["other.nzb".to_owned()], &[])
            .await
            .expect("by name")
            .map(|j| (j.id, j.same_release)),
        Some((in_flight.id, true))
    );
    assert_eq!(
        db.in_flight_queue(&["renamed.nzb".to_owned()], &[])
            .await
            .expect("no group"),
        None
    );

    // History retention: the window prunes only entries past it, and `None` keeps all.
    let day: i64 = 24 * 60 * 60 * 1000;
    let entry = |age_days: i64| HistoryEntry {
        id: JobId::new(),
        created_at: infinidysk_db::now_ms() - age_days * day,
        file_name: "keep.nzb".into(),
        job_name: "keep".into(),
        category: "manual".into(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: None,
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    let stale = entry(31);
    let fresh = entry(29);
    db.add_history(&stale, &[], &[]).await.expect("add");
    db.add_history(&fresh, &[], &[]).await.expect("add");
    // Entries this exercise created earlier may already be old, so only the boundary
    // matters here: the 29-day entry survives a 30-day window, the 31-day one does not.
    let pruned = db
        .prune_history(infinidysk_db::now_ms() - 30 * day)
        .await
        .expect("prune");
    assert!(pruned >= 1, "the 31-day entry is past a 30-day window");
    assert!(
        db.history_entry(fresh.id).await.expect("query").is_some(),
        "the entry inside the window stays"
    );
    assert!(
        db.history_entry(stale.id).await.expect("query").is_none(),
        "the entry past it goes"
    );
    db.set_history_retention_days(None);
    assert_eq!(
        db.history_retention_ms(),
        None,
        "None keeps history forever, so nothing is pruned"
    );
    db.set_history_retention_days(Some(7));
    db.prune_history(infinidysk_db::now_ms() - db.history_retention_ms().expect("window"))
        .await
        .expect("prune");
    assert!(
        db.history_entry(fresh.id).await.expect("query").is_none(),
        "a one-week window takes the 29-day entry too"
    );
}

fn forwardable(name: &str) -> QueueEntry {
    QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: format!("{name}.nzb"),
        job_name: name.into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 3,
        nzb_blob: BlobId::new(),
        nzb_size: 3,
        total_bytes: 100,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    }
}

/// Forwarded jobs (#571): the importer leaves them alone, deletes owe the external
/// SABnzbd a delete in the same transaction, retention cleanup does not.
async fn sab_forwards(db: &Db) {
    use infinidysk_db::{DeleteTarget, ForwardState};

    db.set_nzb_retention_days(0);
    let job = forwardable("forwarded");
    let plain = forwardable("plain");
    db.enqueue(&job, b"nzb").await.expect("enqueue");
    db.enqueue(&plain, b"nzb").await.expect("enqueue");
    db.retry_job(job.id, 5, "needs a real downloader")
        .await
        .expect("retry");

    assert!(
        db.start_forward(job.id, "compressed", 7)
            .await
            .expect("start")
    );
    assert!(
        !db.start_forward(job.id, "again", 8).await.expect("start"),
        "one forward per job"
    );
    assert!(
        !db.start_forward(JobId::new(), "gone", 8)
            .await
            .expect("start"),
        "a job that is not queued is not forwarded"
    );
    let forward = db.forward(job.id).await.expect("forward").expect("row");
    assert_eq!(
        (forward.state, forward.reason.as_str(), forward.created_at),
        (ForwardState::Sending, "compressed", 7)
    );
    assert_eq!(forward.external_id, None);
    let queued = db.queue().await.expect("queue");
    let entry = queued
        .iter()
        .find(|j| j.id == job.id)
        .expect("still queued");
    assert_eq!((entry.retry_at, entry.last_error.as_deref()), (None, None));
    let next: Vec<_> = db
        .next_jobs(i64::MAX, 10)
        .await
        .expect("next")
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(
        next,
        [plain.id],
        "the importer never claims a forwarded job"
    );

    assert_eq!(db.due_forwards(0).await.expect("due").len(), 1);
    db.forward_backoff(job.id, "SABnzbd is down", 100)
        .await
        .expect("backoff");
    assert_eq!(db.due_forwards(99).await.expect("due"), []);
    let held = db.forward(job.id).await.expect("forward").expect("row");
    assert_eq!(
        (
            held.attempts,
            held.next_attempt_at,
            held.last_error.as_deref()
        ),
        (1, Some(100), Some("SABnzbd is down"))
    );
    assert_eq!(db.due_forwards(100).await.expect("due").len(), 1);

    assert!(db.forward_sent(job.id, "nzo_1", 101).await.expect("sent"));
    db.forward_progress(job.id, "Downloading", Some(250))
        .await
        .expect("progress");
    let sent = db.forward(job.id).await.expect("forward").expect("row");
    assert_eq!(
        (
            sent.state,
            sent.external_id.as_deref(),
            sent.external_status.as_deref(),
            sent.progress_permille,
            sent.attempts,
            sent.last_error.as_deref(),
        ),
        (
            ForwardState::Sent,
            Some("nzo_1"),
            Some("Downloading"),
            Some(250),
            0,
            None
        )
    );

    // Removing the queued job owes the external SABnzbd a delete, with files, in the
    // same transaction.
    assert!(db.remove_job(job.id).await.expect("remove"));
    assert_eq!(db.forward(job.id).await.expect("forward"), None, "cascaded");
    let owed = db.forward_deletes().await.expect("deletes");
    assert_eq!(owed.len(), 1);
    assert_eq!(
        (
            owed[0].external_id.as_str(),
            owed[0].target,
            owed[0].del_files
        ),
        ("nzo_1", DeleteTarget::Queue, true)
    );
    db.forward_delete_backoff("nzo_1", "SABnzbd is down", 50)
        .await
        .expect("backoff");
    assert_eq!(db.due_forward_deletes(49).await.expect("due"), []);
    assert_eq!(db.due_forward_deletes(50).await.expect("due").len(), 1);
    db.forward_delete_done("nzo_1").await.expect("done");
    assert_eq!(db.forward_deletes_pending().await.expect("count"), 0);

    // Removing a job that has no nzo_id yet, or that was never forwarded, owes nothing.
    let unsent = forwardable("unsent");
    db.enqueue(&unsent, b"nzb").await.expect("enqueue");
    assert!(
        db.start_forward(unsent.id, "solid", 9)
            .await
            .expect("start")
    );
    assert!(db.remove_job(unsent.id).await.expect("remove"));
    assert!(db.remove_job(plain.id).await.expect("remove"));
    assert_eq!(db.forward_deletes().await.expect("deletes"), []);

    // A send that finishes after its job was deleted queues the new id for deletion.
    let late = forwardable("late");
    db.enqueue(&late, b"nzb").await.expect("enqueue");
    assert!(db.start_forward(late.id, "solid", 9).await.expect("start"));
    assert!(db.remove_job(late.id).await.expect("remove"));
    assert!(
        !db.forward_sent(late.id, "nzo_late", 11)
            .await
            .expect("sent")
    );
    let owed = db.forward_deletes().await.expect("deletes");
    assert_eq!(
        (
            owed[0].external_id.as_str(),
            owed[0].target,
            owed[0].del_files
        ),
        ("nzo_late", DeleteTarget::Queue, true)
    );
    db.forward_delete_done("nzo_late").await.expect("done");

    // Finishing a forwarded job moves its nzo_id to history, where deleting the entry owes
    // a delete with the caller's `del_files`; the retention cleanup owes none.
    let mut history = Vec::new();
    for (name, id) in [("kept", "nzo_a"), ("files", "nzo_b"), ("pruned", "nzo_c")] {
        let job = forwardable(name);
        db.enqueue(&job, b"nzb").await.expect("enqueue");
        assert!(db.start_forward(job.id, "solid", 9).await.expect("start"));
        assert!(db.forward_sent(job.id, id, 10).await.expect("sent"));
        let entry = HistoryEntry {
            id: job.id,
            created_at: 3,
            file_name: job.file_name.clone(),
            job_name: job.job_name.clone(),
            category: job.category.clone(),
            status: JobStatus::Completed,
            total_bytes: 100,
            download_seconds: 0,
            fail_message: None,
            download_dir: None,
            nzb_blob: Some(job.nzb_blob),
            storage: Some(format!("/done/{name}")),
            indexer_name: None,
            external_id: Some(id.into()),
        };
        assert!(
            db.finish_job(&entry, &[], &[], &[], &[])
                .await
                .expect("finish"),
            "the job was queued"
        );
        history.push(entry);
    }
    assert_eq!(db.forward(history[0].id).await.expect("forward"), None);
    let stored = db
        .history_entry(history[0].id)
        .await
        .expect("entry")
        .expect("row");
    assert_eq!(stored.external_id.as_deref(), Some("nzo_a"));
    assert_eq!(stored.storage.as_deref(), Some("/done/kept"));

    assert_eq!(
        db.delete_history(&[history[0].id]).await.expect("delete"),
        1
    );
    assert_eq!(
        db.delete_history_with(&[history[1].id], Some(true))
            .await
            .expect("delete"),
        1
    );
    assert!(db.prune_history(i64::MAX).await.expect("prune") >= 1);
    assert_eq!(db.history_entry(history[2].id).await.expect("entry"), None);
    let owed: Vec<_> = db
        .forward_deletes()
        .await
        .expect("deletes")
        .into_iter()
        .map(|d| (d.external_id, d.target, d.del_files))
        .collect();
    assert_eq!(
        owed,
        [
            ("nzo_a".to_owned(), DeleteTarget::History, false),
            ("nzo_b".to_owned(), DeleteTarget::History, true),
        ],
        "retention cleanup owes nothing"
    );
    // A second delete for the same id keeps the stronger `del_files`.
    db.owe_forward_delete("nzo_a", DeleteTarget::History, true, 20)
        .await
        .expect("owe");
    db.owe_forward_delete("nzo_a", DeleteTarget::History, false, 21)
        .await
        .expect("owe");
    let again = db.forward_deletes().await.expect("deletes");
    assert!(
        again
            .iter()
            .find(|d| d.external_id == "nzo_a")
            .expect("row")
            .del_files
    );
    for d in again {
        db.forward_delete_done(&d.external_id).await.expect("done");
    }
}

/// Runs `operation` while another connection holds the SQLite write lock, releases the
/// lock after half a second and returns the result. The operation has to wait for the lock:
/// on the old code a transaction that reads first ends within milliseconds with
/// "database is locked", which the poll catches; a slow runner only delays that.
async fn while_another_writer_holds_the_lock<T: Send + 'static>(
    url: &str,
    operation: impl std::future::Future<Output = T> + Send + 'static,
) -> T {
    let raw = sqlx::SqlitePool::connect(url).await.expect("open");
    let mut tx = raw.begin().await.expect("begin");
    sqlx::query("INSERT INTO blobs (id, data) VALUES ($1, $2)")
        .bind(uuid::Uuid::now_v7())
        .bind(b"x".as_slice())
        .execute(&mut *tx)
        .await
        .expect("write");
    let running = tokio::spawn(operation);
    for _ in 0..25 {
        assert!(
            !running.is_finished(),
            "the operation must wait for the writer, not give up"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tx.commit().await.expect("commit");
    raw.close().await;
    running.await.expect("join")
}

/// A transaction that reads before it writes must wait for another writer instead of
/// failing with `database is locked`: a deferred SQLite transaction cannot upgrade its
/// read lock while another connection holds the write lock, and the busy timeout does not
/// apply to that upgrade (#744).
#[tokio::test]
async fn a_read_then_write_transaction_waits_for_another_writer() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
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
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&job, b"nzb").await.expect("enqueue");

    // `remove_job` reads the forward of the job before it deletes.
    let removed = while_another_writer_holds_the_lock(&url, {
        let db = db.clone();
        async move { db.remove_job(job.id).await }
    })
    .await
    .expect("the removal waits for the writer");
    assert!(removed, "the job was removed");

    // Importing remote warden sources reads the known URLs before it inserts.
    let specs = [(
        "remote".to_owned(),
        "Remote".to_owned(),
        Some("https://example.invalid/list.json".to_owned()),
        "full".to_owned(),
        12,
    )];
    let imported = while_another_writer_holds_the_lock(&url, {
        let db = db.clone();
        async move { db.warden_import_remote_sources(&specs).await }
    })
    .await
    .expect("the import waits for the writer");
    assert_eq!(imported, (1, 0));

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// A write transaction that finds nothing to change must give the SQLite write lock back
/// before it returns. A dropped sqlx transaction rolls back only in the background, and
/// `BEGIN IMMEDIATE` takes the lock at the start, so another writer would see
/// `database is locked`. The second connection has no busy timeout, so a lock that is
/// still held fails the test at once.
#[tokio::test]
async fn a_write_that_changes_nothing_releases_the_write_lock() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    let db = Db::connect(&url).await.expect("connect");
    db.write_config(&[("present", "1")], &[])
        .await
        .expect("seed");
    let other = sqlx::SqlitePool::connect(&url).await.expect("second pool");
    let mut other = other.acquire().await.expect("second connection");
    sqlx::query("PRAGMA busy_timeout = 0")
        .execute(&mut *other)
        .await
        .expect("disable busy timeout");

    for _ in 0..200 {
        assert!(
            !db.update_config_entry("missing", |_| Some("v".into()))
                .await
                .expect("missing entry")
        );
        sqlx::query("BEGIN IMMEDIATE; ROLLBACK;")
            .execute(&mut *other)
            .await
            .expect("write after a missing entry");
        assert!(
            !db.update_config_entry("present", |_| None)
                .await
                .expect("declined update")
        );
        sqlx::query("BEGIN IMMEDIATE; ROLLBACK;")
            .execute(&mut *other)
            .await
            .expect("write after a declined update");
        assert_eq!(
            db.delete_item_in_state(ItemId::new(), HealthState::Unchecked)
                .await
                .expect("unknown item"),
            infinidysk_db::Guarded::NotFound
        );
        sqlx::query("BEGIN IMMEDIATE; ROLLBACK;")
            .execute(&mut *other)
            .await
            .expect("write after an unknown item");
    }
    drop(other);
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn totp_enrollment_replay_and_recovery_codes_are_claimed_once() {
    use infinidysk_db::Role;
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    assert!(
        db.create_user("ann", "hash", Role::User)
            .await
            .expect("create")
    );
    // Enrollment is pending until confirmed, and a pending secret is not a second factor.
    assert!(db.totp_start("ann", "SECRET").await.expect("start"));
    assert_eq!(
        db.totp_pending("ann").await.expect("pending").as_deref(),
        Some("SECRET")
    );
    assert_eq!(db.totp_secrets().await.expect("secrets").len(), 0);
    assert!(!db.totp_start("nobody", "X").await.expect("start"));
    // A different secret cannot confirm.
    let codes = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
    assert!(
        !db.totp_enable("ann", "OTHER", &codes, 10)
            .await
            .expect("enable")
    );
    assert!(
        db.totp_enable("ann", "SECRET", &codes, 10)
            .await
            .expect("enable")
    );
    assert_eq!(
        db.totp_secrets().await.expect("secrets"),
        [("ann".to_owned(), "SECRET".to_owned())]
    );
    assert!(
        !db.totp_start("ann", "NEW").await.expect("start"),
        "already on"
    );
    // A step is accepted once, and only forward.
    assert!(!db.totp_use_step("ann", 10).await.expect("step"));
    assert!(db.totp_use_step("ann", 11).await.expect("step"));
    assert!(!db.totp_use_step("ann", 11).await.expect("replay"));
    assert!(!db.totp_use_step("ann", 9).await.expect("older"));
    assert_eq!(db.totp_last_step("ann").await.expect("last"), 11);
    // A recovery code is spent by the first writer; the second sees the list changed.
    let left = vec!["a".to_owned(), "c".to_owned()];
    assert!(
        db.totp_spend_recovery("ann", &codes, &left)
            .await
            .expect("spend")
    );
    assert!(
        !db.totp_spend_recovery("ann", &codes, &left)
            .await
            .expect("race")
    );
    assert_eq!(db.totp_recovery("ann").await.expect("recovery"), left);
    let epochs = |rows: Vec<(String, Option<String>, i64)>| {
        rows.into_iter().map(|r| (r.1, r.2)).collect::<Vec<_>>()
    };
    assert_eq!(
        epochs(db.totp_accounts().await.expect("accounts")),
        [(Some("SECRET".to_owned()), 1)]
    );
    // Clearing removes everything, so the next enrollment starts clean.
    assert!(db.totp_clear("ann").await.expect("clear"));
    assert!(!db.totp_clear("ann").await.expect("clear"));
    assert_eq!(db.totp_secrets().await.expect("secrets").len(), 0);
    assert_eq!(db.totp_recovery("ann").await.expect("recovery").len(), 0);
    assert_eq!(db.totp_last_step("ann").await.expect("last"), 0);
    // The epoch outlives the secret, so a session from before the enrollment stays dead.
    assert_eq!(
        epochs(db.totp_accounts().await.expect("accounts")),
        [(None, 2)]
    );
    db.close().await;
}

#[tokio::test]
async fn passkeys_are_stored_per_account_and_removing_one_ends_sessions() {
    use infinidysk_db::{PasskeyRow, Role};
    let path = temp_sqlite();
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    assert!(
        db.create_user("ann", "hash", Role::User)
            .await
            .expect("create")
    );
    let row = |id: &str, user: &str, at: i64| PasskeyRow {
        id: id.to_owned(),
        username: user.to_owned(),
        label: format!("key {id}"),
        credential: "{}".to_owned(),
        created_at: at,
        last_used_at: None,
    };
    assert!(db.add_passkey(&row("a", "ann", 1)).await.expect("add"));
    assert!(db.add_passkey(&row("b", "ann", 2)).await.expect("add"));
    assert!(
        !db.add_passkey(&row("a", "bob", 3)).await.expect("same id"),
        "a credential id is unique"
    );
    db.passkey_used("a", "{\"counter\":5}", 99)
        .await
        .expect("used");
    let mine = db.passkeys("ann").await.expect("list");
    assert_eq!(
        mine.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(
        (mine[0].credential.as_str(), mine[0].last_used_at),
        ("{\"counter\":5}", Some(99))
    );
    // Removing bumps the epoch; a wrong owner removes nothing.
    assert!(!db.remove_passkey("bob", "a").await.expect("other account"));
    assert_eq!(db.totp_accounts().await.expect("accounts").len(), 0);
    assert!(db.remove_passkey("ann", "a").await.expect("remove"));
    assert_eq!(
        db.totp_accounts().await.expect("accounts"),
        [("ann".to_owned(), None, 1)]
    );
    assert_eq!(db.clear_passkeys("ann").await.expect("clear"), 1);
    assert_eq!(
        db.totp_accounts().await.expect("accounts"),
        [("ann".to_owned(), None, 2)]
    );
    assert_eq!(db.clear_passkeys("ann").await.expect("clear"), 0);
    // Deleting the account deletes its passkeys.
    assert!(db.add_passkey(&row("c", "ann", 4)).await.expect("add"));
    assert!(db.delete_user("ann").await.expect("delete"));
    assert_eq!(db.passkeys("ann").await.expect("list").len(), 0);
    db.close().await;
}

/// What the play routes keep across restarts: read back until it expires, and bounded.
async fn play_cache(db: &Db) {
    use infinidysk_db::play_cache::Kind;
    let put = async |kind, key: &str, value: &[u8], expires_at| {
        db.play_cache_put(kind, key, value, expires_at)
            .await
            .expect("put");
    };
    put(Kind::Inspection, "a", b"one", 2_000).await;
    put(Kind::Inspection, "a", b"two", 3_000).await;
    put(Kind::Inspection, "b", b"old", 1_000).await;
    put(Kind::Inspection, "c", b"new", 4_000).await;
    put(Kind::Geometry, "a", b"geo", 5_000).await;
    let get = async |kind, key: &str| db.play_cache_get(kind, key, 1_500).await.expect("get");
    assert_eq!(
        get(Kind::Inspection, "a").await.as_deref(),
        Some(&b"two"[..])
    );
    assert_eq!(get(Kind::Inspection, "b").await, None, "expired");
    assert_eq!(get(Kind::Geometry, "a").await.as_deref(), Some(&b"geo"[..]));
    let all = db.play_cache_all(Kind::Geometry, 1_500).await.expect("all");
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].key.as_str(), all[0].expires_at), ("a", 5_000));
    // Expired rows go, and each kind keeps only the rows that live longest.
    assert_eq!(db.play_cache_prune(1_500, 1).await.expect("prune"), 2);
    assert_eq!(get(Kind::Inspection, "a").await, None, "over the row limit");
    assert_eq!(
        get(Kind::Inspection, "c").await.as_deref(),
        Some(&b"new"[..])
    );
    assert_eq!(get(Kind::Geometry, "a").await.as_deref(), Some(&b"geo"[..]));
}

#[tokio::test]
async fn unread_members_counts_arr_link_holds_as_owned() {
    let db = Db::connect("sqlite::memory:").await.expect("connect");
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let cat = Item::child(&content, "tv", ItemKind::Directory).expect("valid");
    db.insert(std::slice::from_ref(&cat), &[])
        .await
        .expect("insert");
    let items = unread_tree(&cat, "job", 10, false);
    let job = JobId::new();
    db.add_history(
        &unread_entry(job, items[0].id, JobStatus::Completed, 20),
        &items,
        &[],
    )
    .await
    .expect("history");

    let primary = uuid::Uuid::now_v7();
    let secondary = uuid::Uuid::now_v7();
    db.record_owner(primary, items[1].id, Some(1), "/tv/a.mkv", Some(job))
        .await
        .expect("record primary owner");
    assert!(
        !db.record_link_owner(secondary, &items[1], Some(2), "/data/a.mkv", None)
            .await
            .expect("record hold"),
        "a link from a second instance creates a hold while the primary owns the download"
    );
    db.forget_owners(primary, &infinidysk_db::OwnedFile::Path("/tv/a.mkv".into()))
        .await
        .expect("forget primary owner");

    let root = db
        .unread_roots(1_000)
        .await
        .expect("query")
        .into_iter()
        .find(|r| r.dir == items[0].id)
        .expect("listed");
    let members = db.unread_members(&root).await.expect("query");
    let file = members
        .iter()
        .find(|m| m.id == items[1].id)
        .expect("file member");
    assert!(file.owned, "arr_link_holds must protect unread downloads");
}
