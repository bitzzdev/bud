use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls, Row};

pub type Result<T> = std::result::Result<T, tokio_postgres::Error>;

pub async fn connect() -> std::result::Result<Client, Box<dyn std::error::Error>> {
    let (db, connection) = tokio_postgres::connect(&std::env::var("DATABASE_URL")?, NoTls).await?;
    tokio::spawn(async move {
        if connection.await.is_err() {
            eprintln!("Database connection closed");
        }
    });
    // The worker expects the web service to initialize the schema first.
    Ok(db)
}

pub async fn event(db: &Client, id: &str, kind: &str, body: &str) -> Result<()> {
    db.execute(
        "INSERT INTO events (run_id,kind,body) VALUES ($1,$2,$3)",
        &[&id, &kind, &body],
    )
    .await?;
    Ok(())
}

pub async fn transition(
    db: &Client,
    id: &str,
    from: &str,
    to: &str,
    kind: &str,
    body: &str,
    task: Option<Value>,
) -> Result<bool> {
    let count = db.execute(
        "WITH changed AS (UPDATE runs SET status=$3, task=COALESCE($6,task) WHERE id=$1 AND status=$2 RETURNING id)
         INSERT INTO events (run_id,kind,body) SELECT id,$4,$5 FROM changed",
        &[&id,&from,&to,&kind,&body,&task],
    ).await?;
    Ok(count == 1)
}

pub const RUN_FIELDS: &str = "id,status,provider,model,prompt,name,created_at::text,agent";

pub fn run(row: Row) -> Value {
    json!({
        "id":row.get::<_,String>(0),"status":row.get::<_,String>(1),
        "provider":row.get::<_,String>(2),"model":row.get::<_,String>(3),
        "prompt":row.get::<_,String>(4),"name":row.get::<_,String>(5),
        "created":row.get::<_,String>(6),"agent":row.get::<_,String>(7)
    })
}

pub async fn events(db: &Client, id: &str, cursor: i64) -> Result<Vec<(i64, Value)>> {
    let rows = db.query(
        "SELECT id,kind,body,created_at::text FROM events WHERE run_id=$1 AND id>$2 ORDER BY id LIMIT 100",
        &[&id,&cursor],
    ).await?;
    Ok(rows.into_iter().map(|row| {
        let id:i64 = row.get(0);
        (id,json!({"id":id, "kind":row.get::<_,String>(1), "body":row.get::<_,String>(2), "created":row.get::<_,String>(3)}))
    }).collect())
}

pub async fn run_conversation(db: &Client, id: &str) -> Result<Vec<Value>> {
    let rows=db.query("SELECT kind,body FROM
        (SELECT id,kind,body FROM events WHERE run_id=$1 AND kind IN ('owner','answer') ORDER BY id DESC LIMIT 20) AS recent
        ORDER BY id",&[&id]).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kind: String = row.get(0);
            let body: String = row.get(1);
            json!({"role":if kind=="owner"{"user"}else{"assistant"}, "content":body})
        })
        .collect())
}

pub async fn auto_approve(db: &Client) -> Result<bool> {
    Ok(db
        .query_opt(
            "SELECT auto_approve FROM project_policy WHERE singleton",
            &[],
        )
        .await?
        .is_some_and(|row| row.get(0)))
}

pub async fn notification(db: &Client, run_id: &str, kind: &str, body: &str) -> Result<()> {
    db.execute(
        "INSERT INTO notifications (run_id,kind,body,slack_pending) VALUES ($1,$2,$3,$4)",
        &[&run_id, &kind, &body, &crate::mailbox::slack_enabled()],
    )
    .await?;
    Ok(())
}
