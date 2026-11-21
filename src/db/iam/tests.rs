//! Tests for [`iam`](super).

use super::*;
use crate::db::tls;

fn env_provider(region: &str) -> CredentialsProvider {
    CredentialsProvider::with_env(region, |name| match name {
        "AWS_ACCESS_KEY_ID" => Some("AKIDTEST".into()),
        "AWS_SECRET_ACCESS_KEY" => Some("secret".into()),
        _ => None,
    })
}

fn iam(url: &str) -> Result<IamAuth, IamError> {
    let parsed = tls::parse(url).expect("connection string");
    IamAuth::new(&parsed.options, parsed.user.as_deref(), Some("eu-west-1"), env_provider)
}

#[test]
fn takes_endpoint_and_user_from_the_url() {
    let auth = iam("postgres://planisphere_reader@db.abc.eu-west-1.rds.amazonaws.com:6543/gis")
        .expect("iam");
    assert_eq!(
        (auth.host.as_str(), auth.port, auth.user.as_str()),
        ("db.abc.eu-west-1.rds.amazonaws.com", 6543, "planisphere_reader")
    );
    let default_port = iam("postgres://u@db/gis").expect("iam");
    assert_eq!(default_port.port, 5432);
}

#[test]
fn needs_a_tcp_host_and_a_user() {
    assert_eq!(iam("host=/var/run/postgresql user=u dbname=gis").err(), Some(IamError::NoHost));
    assert_eq!(iam("postgres://%2Fvar%2Frun%2Fpostgresql/gis").err(), Some(IamError::NoHost));
    assert_eq!(iam("postgres://db/gis").err(), Some(IamError::NoUser));
    assert!(iam("host=db.example user=u dbname=gis").is_ok(), "key=value strings name a user too");
}

#[tokio::test]
async fn tokens_are_reused_and_become_the_password() {
    let auth = iam("postgres://reader@db.example:5432/gis").expect("iam");
    let first = auth.token().await.expect("token");
    assert!(first.starts_with("db.example:5432/?Action=connect&DBUser=reader&"), "{first}");
    assert!(
        first.contains("X-Amz-Credential=AKIDTEST%2F")
            && first.contains("%2Feu-west-1%2Frds-db%2F")
    );
    assert_eq!(auth.token().await.expect("token"), first, "reused within ten minutes");
    let pg =
        auth.authenticate(tls::parse("postgres://reader@db.example/gis").expect("url").options);
    // sqlx has no password getter; its Debug output carries the field.
    assert!(format!("{:?}", pg.await).contains(&format!("password: Some({first:?})")));
}

#[tokio::test]
async fn attached_pools_open_connections_with_the_token() {
    let auth = Arc::new(iam("postgres://reader@db.example:5432/gis?sslmode=require").expect("iam"));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy_with(tls::parse("postgres://reader@db.example/gis").expect("url").options);
    auth.attach(&pool).await;
    let token = auth.token().await.expect("token");
    let options = format!("{:?}", pool.connect_options());
    assert!(options.contains(&format!("password: Some({token:?})")), "{options}");
    pool.close().await;
}
