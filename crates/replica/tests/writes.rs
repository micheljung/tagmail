//! Intents against an in-process server: optimistic overlay, flush with
//! op-id dedupe, failures surfaced, expiry and server-side completion.

mod common;

use common::{DAY, Fixture, now};
use tagmail_api_core::ops_dto::{OpDto, OpKindDto, OpStatusDto};
use tagmail_api_core::writes::{OpRequest, Submitted, WriteError, WriteResult};
use tagmail_api_core::{Store, View};
use tagmail_core::ops::OpKind;
use tagmail_core::{EmailId, MailboxRowId, ThreadId};
use tagmail_replica::Replica;
use tagmail_replica::intents::{EXPIRED, Intent, IntentState, NO_VERDICT, SENT_TTL_SECS};
use tagmail_replica::router::NEEDS_CONNECTION;
use tagmail_store::{ChangeOp, Entity, NewChange, changes};

fn op(op_id: &str, kind: OpKind) -> OpRequest {
    OpRequest {
        op_id: op_id.into(),
        kind,
        thread_ids: vec![ThreadId(2)],
        email_ids: Vec::new(),
        label: None,
        mailbox: None,
    }
}

async fn inbox(replica: &Replica) -> Vec<ThreadId> {
    replica
        .store()
        .unwrap()
        .view_index(View::Inbox)
        .await
        .unwrap()
        .ids
}

async fn unread(replica: &Replica) -> u32 {
    replica
        .store()
        .unwrap()
        .threads(vec![ThreadId(2)])
        .await
        .unwrap()
        .rows[0]
        .unread_count
}

fn state(replica: &Replica, op_id: &str) -> (IntentState, Option<String>) {
    let i = replica.durable().intent(op_id).unwrap().unwrap();
    (i.state, i.error)
}

#[tokio::test]
async fn an_intent_shows_before_flush_and_a_replay_stays_one_op() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    assert_eq!(inbox(&replica).await, vec![ThreadId(2)]);
    let head = replica.store().unwrap().head().await.unwrap();

    let Submitted::Created(created) = replica
        .submit_op(op("op-a", OpKind::Archive))
        .await
        .unwrap()
    else {
        panic!("not created");
    };

    assert_eq!(created.status, OpStatusDto::Pending);
    assert_eq!(inbox(&replica).await, Vec::<ThreadId>::new());
    let archive = replica
        .store()
        .unwrap()
        .view_index(View::Mailbox(MailboxRowId(2)))
        .await
        .unwrap()
        .ids;
    assert_eq!(archive, vec![ThreadId(2)]);
    assert!(f.server_ops().await.is_empty(), "nothing flushed yet");
    let logged = replica.store().unwrap().head().await.unwrap();
    assert!(
        logged.seq > head.seq,
        "the overlay is in the local change log"
    );
    assert!(matches!(
        replica
            .submit_op(op("op-a", OpKind::Archive))
            .await
            .unwrap(),
        Submitted::Existing(_)
    ));

    replica.flush().await.unwrap();
    assert_eq!(state(&replica, "op-a").0, IntentState::Sent);
    replica
        .durable()
        .conn()
        .execute("UPDATE intent SET state = 'pending', next_at = NULL", [])
        .unwrap();
    replica.flush().await.unwrap();

    let ops = f.server_ops().await;
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(ops[0]["opId"], "op-a");
    assert_eq!(state(&replica, "op-a").0, IntentState::Sent);
    assert_eq!(
        inbox(&replica).await,
        Vec::<ThreadId>::new(),
        "still projected"
    );
    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_target_deleted_on_the_server_fails_the_intent_visibly() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-r", OpKind::MarkRead))
        .await
        .unwrap();
    assert_eq!(unread(&replica).await, 0);
    f.server
        .store()
        .cache()
        .write(|tx| {
            tx.execute_batch("DELETE FROM location; DELETE FROM message;")?;
            Ok(())
        })
        .await
        .unwrap();

    replica.flush().await.unwrap();

    let (s, error) = state(&replica, "op-r");
    assert_eq!(s, IntentState::Failed);
    assert!(error.unwrap().contains("no such"));
    assert_eq!(unread(&replica).await, 1, "the overlay is gone");
    let failed = replica.list_ops(Some(OpStatusDto::Failed)).await.unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].op_id, "op-r");
    replica.discard_op("op-r".into()).await.unwrap();
    assert!(replica.list_ops(None).await.unwrap().is_empty());
    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_intent_older_than_ninety_days_expires_instead_of_flushing() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .durable()
        .add_intent(&Intent {
            op_id: "op-old".into(),
            seq: 0,
            kind: OpKind::Star,
            account_id: f.account,
            email_ids: [EmailId::parse("g:10").unwrap()].into(),
            label: None,
            mailbox: None,
            created_at: now() - 91 * DAY,
            state: IntentState::Pending,
            attempts: 0,
            next_at: None,
            error: None,
        })
        .unwrap();

    replica.flush().await.unwrap();

    assert_eq!(
        state(&replica, "op-old"),
        (IntentState::Failed, Some(EXPIRED.to_owned()))
    );
    assert!(f.server_ops().await.is_empty());
    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_server_op_change_settles_the_intent() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica.submit_op(op("op-s", OpKind::Star)).await.unwrap();
    replica.flush().await.unwrap();
    let starred = |r: &Replica| {
        let store = r.store().unwrap();
        async move { store.threads(vec![ThreadId(2)]).await.unwrap().rows[0].starred }
    };
    assert!(starred(&replica).await);

    let done = OpDto {
        op_id: "op-s".into(),
        seq: 1,
        account_id: f.account,
        kind: OpKindDto::Star,
        status: OpStatusDto::Done,
        error: None,
        attempts: 1,
        thread_ids: Vec::new(),
        label: None,
        mailbox_id: None,
        created_at: now(),
        domain: tagmail_api_core::ops_dto::OpDomainDto::Mail,
        calendar: None,
        contact: None,
    };
    let payload = serde_json::to_string(&done).unwrap();
    f.server
        .store()
        .cache()
        .write(move |tx| {
            changes::append(
                tx,
                &NewChange {
                    entity: Entity::Op,
                    entity_id: 1,
                    op: ChangeOp::Upsert,
                    payload: Some(payload),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    replica.sync_once().await.unwrap();

    assert_eq!(state(&replica, "op-s").0, IntentState::Done);
    assert!(
        !starred(&replica).await,
        "without the overlay the replica shows the server state again"
    );
    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_sent_intent_settles_after_a_rebootstrap_skipped_its_verdict() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-s", OpKind::MarkRead))
        .await
        .unwrap();
    replica.flush().await.unwrap();
    assert_eq!(state(&replica, "op-s").0, IntentState::Sent);
    let mut settled = 0;
    for _ in 0..200 {
        settled = f
            .server
            .store()
            .config()
            .write(|tx| {
                Ok(tx.execute(
                    "UPDATE pending_op SET state = 'done' WHERE op_id = 'op-s' AND state != 'running'",
                    [],
                )?)
            })
            .await
            .unwrap();
        if settled == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(settled, 1);

    replica.rebootstrap().await.unwrap();
    replica.flush().await.unwrap();

    assert_eq!(state(&replica, "op-s").0, IntentState::Done);
}

/// Discards, waiting while the server's executor holds the op `running`.
async fn discard(replica: &Replica, op_id: &str) -> WriteResult<()> {
    for _ in 0..200 {
        match replica.discard_op(op_id.into()).await {
            Err(WriteError::Conflict(m)) if m.contains("being applied") => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
    panic!("{op_id} kept running on the server");
}

/// The server took the op but its answer was lost: the replica still
/// holds the intent `pending`.
#[tokio::test]
async fn discarding_an_op_whose_answer_was_lost_deletes_it_on_the_server() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-lost", OpKind::Archive))
        .await
        .unwrap();
    replica.flush().await.unwrap();
    assert_eq!(f.server_ops().await.len(), 1);
    replica
        .durable()
        .conn()
        .execute("UPDATE intent SET state = 'pending', next_at = NULL", [])
        .unwrap();

    discard(&replica, "op-lost").await.unwrap();
    replica.flush().await.unwrap();

    assert!(replica.durable().intent("op-lost").unwrap().is_none());
    let ops = f.server_ops().await;
    assert!(ops.is_empty(), "the server still runs it: {ops:?}");
    assert_eq!(inbox(&replica).await, vec![ThreadId(2)]);
}

/// The server holds the op past the replica's 24 h wait for a verdict.
#[tokio::test]
async fn discarding_an_op_without_a_verdict_deletes_it_on_the_server() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-slow", OpKind::Archive))
        .await
        .unwrap();
    replica.flush().await.unwrap();
    assert_eq!(state(&replica, "op-slow").0, IntentState::Sent);
    replica
        .durable()
        .conn()
        .execute(
            "UPDATE intent SET sent_at = ?1, next_at = ?2",
            [now() - SENT_TTL_SECS - 1, now() + DAY],
        )
        .unwrap();
    replica.flush().await.unwrap();
    assert_eq!(
        state(&replica, "op-slow"),
        (IntentState::Failed, Some(NO_VERDICT.to_owned()))
    );
    assert_eq!(f.server_ops().await.len(), 1, "still queued there");

    discard(&replica, "op-slow").await.unwrap();
    replica.flush().await.unwrap();

    assert!(replica.durable().intent("op-slow").unwrap().is_none());
    let ops = f.server_ops().await;
    assert!(ops.is_empty(), "the server still runs it: {ops:?}");
}

#[tokio::test]
async fn an_op_the_server_may_hold_is_not_discarded_offline() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-off", OpKind::Archive))
        .await
        .unwrap();
    replica.flush().await.unwrap();
    replica
        .durable()
        .conn()
        .execute("UPDATE intent SET state = 'pending', next_at = NULL", [])
        .unwrap();
    f.server.shutdown().await.unwrap();

    let refused = replica.discard_op("op-off".into()).await;

    assert!(
        matches!(&refused, Err(WriteError::Conflict(m)) if m == NEEDS_CONNECTION),
        "{refused:?}"
    );
    assert_eq!(state(&replica, "op-off").0, IntentState::Pending);
    assert_eq!(
        inbox(&replica).await,
        Vec::<ThreadId>::new(),
        "still projected"
    );
}

#[tokio::test]
async fn an_op_never_sent_is_discarded_offline() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-local", OpKind::Archive))
        .await
        .unwrap();
    f.server.shutdown().await.unwrap();

    replica.discard_op("op-local".into()).await.unwrap();

    assert!(replica.durable().intent("op-local").unwrap().is_none());
    assert_eq!(inbox(&replica).await, vec![ThreadId(2)]);
}

#[tokio::test]
async fn an_op_the_server_does_not_know_is_discarded() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-gone", OpKind::Archive))
        .await
        .unwrap();
    replica.durable().mark_posted("op-gone").unwrap();

    replica.discard_op("op-gone".into()).await.unwrap();

    assert!(replica.durable().intent("op-gone").unwrap().is_none());
    assert!(f.server_ops().await.is_empty());
}

#[tokio::test]
async fn an_op_running_on_the_server_is_not_discarded() {
    let f = Fixture::start().await;
    let replica = f.replica().await;
    replica
        .submit_op(op("op-run", OpKind::Archive))
        .await
        .unwrap();
    replica.flush().await.unwrap();
    replica
        .durable()
        .conn()
        .execute("UPDATE intent SET state = 'pending', next_at = NULL", [])
        .unwrap();
    let mut running = 0;
    for _ in 0..200 {
        running = f
            .server
            .store()
            .config()
            .write(|tx| {
                Ok(tx.execute(
                    "UPDATE pending_op SET state = 'running', next_at = ?1 \
                     WHERE op_id = 'op-run' AND state = 'pending'",
                    [now() + DAY],
                )?)
            })
            .await
            .unwrap();
        if running == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(running, 1);

    let refused = replica.discard_op("op-run".into()).await;

    assert!(
        matches!(&refused, Err(WriteError::Conflict(m)) if m.contains("being applied")),
        "{refused:?}"
    );
    assert_eq!(state(&replica, "op-run").0, IntentState::Pending);
    assert_eq!(f.server_ops().await.len(), 1);
}
