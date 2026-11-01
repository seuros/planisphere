//! Tests for [`iam`](super).

use std::str::FromStr;

use super::*;

fn env_provider(region: &str) -> CredentialsProvider {
    CredentialsProvider::with_env(region, |name| match name {
        "AWS_ACCESS_KEY_ID" => Some("AKIDTEST".into()),
        "AWS_SECRET_ACCESS_KEY" => Some("secret".into()),
        _ => None,
    })
}

fn config(url: &str) -> tokio_postgres::Config {
    tokio_postgres::Config::from_str(url).expect("connection string")
}

#[test]
fn takes_endpoint_and_user_from_the_url() {
    let auth = IamAuth::new(
        &config("postgres://planisphere_reader@db.abc.eu-west-1.rds.amazonaws.com:6543/gis"),
        Some("eu-west-1"),
        env_provider,
    )
    .expect("iam");
    assert_eq!(
        (auth.host.as_str(), auth.port, auth.user.as_str()),
        ("db.abc.eu-west-1.rds.amazonaws.com", 6543, "planisphere_reader")
    );
    let default_port =
        IamAuth::new(&config("postgres://u@db/gis"), Some("eu-west-1"), env_provider).expect("iam");
    assert_eq!(default_port.port, 5432);
}

#[test]
fn needs_a_tcp_host_and_a_user() {
    let unix = IamAuth::new(
        &config("host=/var/run/postgresql user=u dbname=gis"),
        Some("eu-west-1"),
        env_provider,
    );
    assert_eq!(unix.err(), Some(IamError::NoHost));
    let nobody = IamAuth::new(&config("postgres://db/gis"), Some("eu-west-1"), env_provider);
    assert_eq!(nobody.err(), Some(IamError::NoUser));
}

#[tokio::test]
async fn tokens_are_reused_and_become_the_password() {
    let auth = IamAuth::new(
        &config("postgres://reader@db.example:5432/gis"),
        Some("eu-west-1"),
        env_provider,
    )
    .expect("iam");
    let first = auth.token().await.expect("token");
    assert!(first.starts_with("db.example:5432/?Action=connect&DBUser=reader&"), "{first}");
    assert!(
        first.contains("X-Amz-Credential=AKIDTEST%2F")
            && first.contains("%2Feu-west-1%2Frds-db%2F")
    );
    assert_eq!(auth.token().await.expect("token"), first, "reused within ten minutes");
    let pg = auth.authenticate(&config("postgres://reader@db.example:5432/gis")).await;
    assert_eq!(pg.get_password(), Some(first.as_bytes()));
}
