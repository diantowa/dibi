//! What happens when the server drops the connection under a running session.
mod common;

use common::{connect_or_skip, postgres_profile};

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_connection_is_noticed_and_a_new_one_works() {
    let Some(victim) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let Some(killer) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let pid = victim
        .execute("SELECT pg_backend_pid()", 1)
        .await
        .unwrap()
        .rows[0][0]
        .clone()
        .unwrap();
    assert!(!victim.is_closed(), "a live connection is not closed");
    killer
        .execute(&format!("SELECT pg_terminate_backend({pid})"), 1)
        .await
        .unwrap();
    // The next statement fails, and the connection says it is gone.
    let error = victim
        .execute("SELECT 1", 1)
        .await
        .expect_err("the backend was terminated");
    eprintln!("error after termination: {error:#}");
    assert!(victim.is_closed(), "{error:#}");
    // A fresh connection is all it takes to carry on.
    let again = connect_or_skip(&postgres_profile()).await.unwrap();
    assert_eq!(again.execute("SELECT 1", 1).await.unwrap().rows.len(), 1);
}
