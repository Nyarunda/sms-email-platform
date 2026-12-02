//! ============================================================================
//! END-TO-END TESTS FOR EVERY API ENDPOINT
//!
//! Each test gets its OWN fresh, empty database (that's what `#[sqlx::test]`
//! does), builds the real app, and sends real HTTP requests into it. No server
//! or network is needed — requests go straight into the routers.
//!
//! Run them:
//!   docker compose up -d
//!   export DATABASE_URL=postgres://platform:platform@localhost:15432/platform
//!   cargo test
//!
//! Sections:
//!
//! ```text
//!    1. Health & protection layers       8. Account endpoints
//!    2. Staff login & sessions           9. Sending SMS
//!    3. Staff roles & management        10. Sending email
//!    4. Account managers (scoping)      11. Batches & tenant isolation
//!    5. Company management by staff     12. Background worker
//!    6. Company users & roles           13. Low-balance alerts
//!    7. API keys & scopes               14. Money safety under concurrency
//! ```
//!
//! ============================================================================

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt; // gives Router the `.oneshot(request)` method
use uuid::Uuid;

use sms_email_platform::config::Config;
use sms_email_platform::models::Channel;
use sms_email_platform::mpesa::{MpesaGateway, StkStatus};
use sms_email_platform::providers::{EmailProvider, FailureKind, SmsProvider};
use sms_email_platform::routes::staff::bootstrap_owner;
use sms_email_platform::routes::topups::{reconcile_once, redact_old_callbacks};
use sms_email_platform::totp;
use sms_email_platform::{alerts, routes, worker, AppState};

const OWNER_EMAIL: &str = "owner@platform.test";
const OWNER_PASSWORD: &str = "owner-passphrase-123";
const ALL_KEY_SCOPES: [&str; 11] = [
    "account:read",
    "transactions:read",
    "notifications:read",
    "sms:send",
    "email:send",
    "batches:read",
    "stats:read",
    "contacts:manage",
    "templates:manage",
    "whatsapp:send",
    "flows:manage",
];

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

struct TestApp {
    public: Router,
    admin: Router,
    state: AppState,
    /// Session token of the platform owner (staff).
    owner: String,
}

/// A company created for a test.
struct Company {
    id: String,
    /// Session token of the company's owner user.
    owner: String,
    /// API key with every scope an API key may have.
    key: String,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl TestApp {
    async fn new(pool: PgPool) -> Self {
        Self::with(
            pool,
            Config::test_defaults(),
            SmsProvider::Console,
            EmailProvider::Console,
        )
        .await
    }

    async fn with(pool: PgPool, config: Config, sms: SmsProvider, email: EmailProvider) -> Self {
        let mpesa = MpesaGateway::simulated(StkStatus::Succeeded);
        Self::with_all(pool, config, sms, email, mpesa).await
    }

    /// An app whose M-Pesa "Safaricom" answers status checks with `verify_result`.
    async fn with_mpesa(pool: PgPool, mpesa: MpesaGateway) -> Self {
        Self::with_all(
            pool,
            Config::test_defaults(),
            SmsProvider::Console,
            EmailProvider::Console,
            mpesa,
        )
        .await
    }

    async fn with_all(
        pool: PgPool,
        config: Config,
        sms: SmsProvider,
        email: EmailProvider,
        mpesa: MpesaGateway,
    ) -> Self {
        assert!(bootstrap_owner(&pool, OWNER_EMAIL, OWNER_PASSWORD)
            .await
            .unwrap());
        let state = AppState::with_providers(pool, config, sms, email).with_mpesa(mpesa);
        let mut app = TestApp {
            public: routes::public_router(state.clone()),
            admin: routes::admin_router(state.clone()),
            state,
            owner: String::new(),
        };
        app.owner = app.staff_login(OWNER_EMAIL, OWNER_PASSWORD).await;
        app
    }

    // ---- raw calls ----

    async fn public(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        send(&self.public, build(method, uri, token, body.as_ref(), &[])).await
    }

    async fn admin(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        send(&self.admin, build(method, uri, token, body.as_ref(), &[])).await
    }

    /// Admin call as the platform owner.
    async fn as_owner(&self, method: &str, uri: &str, body: Option<Value>) -> Reply {
        self.admin(method, uri, Some(&self.owner), body).await
    }

    // ---- logins ----

    async fn staff_login(&self, email: &str, password: &str) -> String {
        let r = self
            .admin(
                "POST",
                "/admin/auth/login",
                None,
                Some(json!({ "email": email, "password": password })),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "staff login failed: {:?}", r.body);
        r.body["token"].as_str().unwrap().to_string()
    }

    async fn user_login(&self, email: &str, password: &str) -> String {
        let r = self
            .public(
                "POST",
                "/v1/auth/login",
                None,
                Some(json!({ "email": email, "password": password })),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "user login failed: {:?}", r.body);
        r.body["token"].as_str().unwrap().to_string()
    }

    /// Logs in with a temporary password and changes it (required before anything else).
    async fn staff_first_login(&self, email: &str, temporary: &str) -> String {
        let token = self.staff_login(email, temporary).await;
        let r = self
            .admin("POST", "/admin/auth/change-password", Some(&token),
                   Some(json!({ "current_password": temporary, "new_password": "staff-own-passphrase-1" })))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        token
    }

    async fn user_first_login(&self, email: &str, temporary: &str) -> String {
        let token = self.user_login(email, temporary).await;
        let r = self
            .public("POST", "/v1/auth/change-password", Some(&token),
                    Some(json!({ "current_password": temporary, "new_password": "user-own-passphrase-1" })))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        token
    }

    /// Owner creates a staff member; returns (id, session token).
    async fn create_staff(&self, role: &str) -> (String, String) {
        let (id, token, _) = self.create_staff_with_enrolment(role).await;
        (id, token)
    }

    /// Like `create_staff`, also returning the one-time 2FA enrolment code.
    async fn create_staff_with_enrolment(&self, role: &str) -> (String, String, String) {
        let email = format!("{role}-{}@platform.test", Uuid::new_v4());
        let r = self
            .as_owner(
                "POST",
                "/admin/staff",
                Some(json!({ "email": email, "name": "Staff", "role": role })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        let enrolment = r.body["two_factor_enrolment_code"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(enrolment.starts_with("en_"));
        let token = self
            .staff_first_login(&email, r.body["temporary_password"].as_str().unwrap())
            .await;
        (r.body["id"].as_str().unwrap().to_string(), token, enrolment)
    }

    /// Owner creates a company; its owner logs in and creates a full-scope API key.
    async fn create_company(&self, name: &str) -> Company {
        let owner_email = format!("boss-{}@company.test", Uuid::new_v4());
        let r = self
            .as_owner(
                "POST",
                "/admin/clients",
                Some(json!({
                    "name": name, "contact_email": "billing@company.test", "sender_id": "TEST",
                    "owner_name": "Boss", "owner_email": owner_email
                })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        let id = r.body["id"].as_str().unwrap().to_string();
        let owner = self
            .user_first_login(
                &owner_email,
                r.body["owner"]["temporary_password"].as_str().unwrap(),
            )
            .await;

        let r = self
            .public(
                "POST",
                "/v1/api-keys",
                Some(&owner),
                Some(json!({ "name": "server", "scopes": ALL_KEY_SCOPES })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        let key = r.body["api_key"].as_str().unwrap().to_string();
        // Creating that key left a security notice; tests start with none.
        sqlx::query("DELETE FROM notifications WHERE client_id = $1 AND kind = 'security'")
            .bind(Uuid::parse_str(&id).unwrap())
            .execute(&self.state.db)
            .await
            .unwrap();
        Company { id, owner, key }
    }

    /// Company owner adds a team member with `role`; returns (id, session token).
    async fn add_member(&self, company: &Company, role: &str) -> (String, String) {
        let email = format!("{role}-{}@company.test", Uuid::new_v4());
        let r = self
            .public(
                "POST",
                "/v1/users",
                Some(&company.owner),
                Some(json!({ "email": email, "name": "Member", "role": role })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        let token = self
            .user_first_login(&email, r.body["temporary_password"].as_str().unwrap())
            .await;
        (r.body["id"].as_str().unwrap().to_string(), token)
    }

    async fn top_up(&self, client_id: &str, channel: &str, credits: i64) {
        let r = self
            .as_owner(
                "POST",
                &format!("/admin/clients/{client_id}/topups"),
                Some(json!({ "channel": channel, "credits": credits, "amount_paid_cents": credits * 10,
                             "payment_reference": format!("PAY-{}", Uuid::new_v4()) })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    }

    async fn balance(&self, client_id: &str, channel: Channel) -> i64 {
        let sql = format!(
            "SELECT {} FROM clients WHERE id = $1::uuid",
            channel.credits_column()
        );
        sqlx::query_scalar(&sql)
            .bind(client_id)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }

    async fn send_sms(&self, token: &str, to: &[&str], message: &str) -> Reply {
        self.public(
            "POST",
            "/v1/sms",
            Some(token),
            Some(json!({ "to": to, "message": message })),
        )
        .await
    }
}

fn build(
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<&Value>,
    extra: &[(&str, &str)],
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn send(router: &Router, request: Request<Body>) -> Reply {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    Reply {
        status,
        headers,
        body,
    }
}

// ===========================================================================
// 1. Health & protection layers
// ===========================================================================

#[sqlx::test]
async fn health_works_on_both_routers(pool: PgPool) {
    let app = TestApp::new(pool).await;
    assert_eq!(
        app.public("GET", "/health", None, None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        app.admin("GET", "/health", None, None).await.status,
        StatusCode::OK
    );
}

#[sqlx::test]
async fn security_headers_are_set(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let r = app.public("GET", "/health", None, None).await;
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    assert_eq!(r.headers["cache-control"], "no-store");
}

#[sqlx::test]
async fn admin_routes_are_not_on_the_public_router(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let r = app
        .public("GET", "/admin/clients", Some(&app.owner), None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn tokens_only_work_on_their_own_side(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    // Staff token on the company API, and company tokens on the staff API: all rejected.
    assert_eq!(
        app.public("GET", "/v1/me", Some(&app.owner), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&company.owner), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&company.key), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn oversized_body_is_rejected(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let huge = "a".repeat(routes::MAX_BODY_BYTES + 1);
    assert_eq!(
        app.send_sms(&company.key, &["+447700900001"], &huge)
            .await
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[sqlx::test]
async fn unknown_fields_malformed_json_and_bad_ids_are_rejected(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    let r = app
        .public(
            "POST",
            "/v1/sms",
            Some(&company.key),
            Some(json!({ "to": ["+447700900001"], "message": "hi", "price": 0 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    let bad_json = Request::builder()
        .method("POST")
        .uri("/v1/sms")
        .header("authorization", format!("Bearer {}", company.key))
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    assert_eq!(
        send(&app.public, bad_json).await.status,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        app.public("GET", "/v1/batches/not-a-uuid", Some(&company.key), None)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

// ===========================================================================
// 2. Staff login & sessions
// ===========================================================================

#[sqlx::test]
async fn staff_login_rejects_bad_credentials_identically(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let wrong_password = app
        .admin(
            "POST",
            "/admin/auth/login",
            None,
            Some(json!({ "email": OWNER_EMAIL, "password": "wrong-password-x" })),
        )
        .await;
    let unknown_email = app
        .admin(
            "POST",
            "/admin/auth/login",
            None,
            Some(json!({ "email": "nobody@x.com", "password": "wrong-password-x" })),
        )
        .await;
    assert_eq!(wrong_password.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown_email.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        wrong_password.body, unknown_email.body,
        "no hint about which part was wrong"
    );
}

#[sqlx::test]
async fn staff_login_is_locked_after_repeated_failures(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.failed_auth_per_minute = 3.0;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let attempt = || {
        app.admin(
            "POST",
            "/admin/auth/login",
            None,
            Some(json!({ "email": OWNER_EMAIL, "password": "guess-guess-guess" })),
        )
    };

    for _ in 0..3 {
        assert_eq!(attempt().await.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(attempt().await.status, StatusCode::TOO_MANY_REQUESTS);
    // Even the right password is refused while locked out.
    let r = app
        .admin(
            "POST",
            "/admin/auth/login",
            None,
            Some(json!({ "email": OWNER_EMAIL, "password": OWNER_PASSWORD })),
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test]
async fn staff_me_logout_and_password_change(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let r = app.as_owner("GET", "/admin/me", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["role"], "owner");

    // A second session for the same person.
    let other_session = app.staff_login(OWNER_EMAIL, OWNER_PASSWORD).await;

    // Wrong current password.
    let r = app
        .as_owner("POST", "/admin/auth/change-password", Some(json!({ "current_password": "nope-nope-nope", "new_password": "a brand new passphrase" })))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Weak new password.
    let r = app
        .as_owner(
            "POST",
            "/admin/auth/change-password",
            Some(json!({ "current_password": OWNER_PASSWORD, "new_password": "short" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Success: the other session is logged out, this one stays.
    let r = app
        .as_owner("POST", "/admin/auth/change-password", Some(json!({ "current_password": OWNER_PASSWORD, "new_password": "a brand new passphrase" })))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&other_session), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.as_owner("GET", "/admin/me", None).await.status,
        StatusCode::OK
    );

    // Logout ends the session.
    assert_eq!(
        app.as_owner("POST", "/admin/auth/logout", None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.as_owner("GET", "/admin/me", None).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn admin_endpoints_require_a_staff_session(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let id = Uuid::new_v4();
    let endpoints = [
        ("GET", "/admin/me".to_string()),
        ("GET", "/admin/staff".to_string()),
        ("POST", "/admin/staff".to_string()),
        ("PATCH", format!("/admin/staff/{id}")),
        ("PUT", format!("/admin/staff/{id}/clients/{id}")),
        ("DELETE", format!("/admin/staff/{id}/clients/{id}")),
        ("GET", "/admin/audit-log".to_string()),
        ("GET", "/admin/clients".to_string()),
        ("GET", "/admin/messages?recipient=0712345678".to_string()),
        ("POST", "/admin/clients".to_string()),
        ("GET", format!("/admin/clients/{id}")),
        ("PATCH", format!("/admin/clients/{id}")),
        ("POST", format!("/admin/clients/{id}/topups")),
        ("GET", format!("/admin/clients/{id}/users")),
        ("POST", format!("/admin/clients/{id}/users")),
        ("POST", "/admin/auth/logout".to_string()),
        ("POST", "/admin/auth/change-password".to_string()),
    ];
    for (method, uri) in endpoints {
        for token in [None, Some("st_fake"), Some("garbage")] {
            let r = app.admin(method, &uri, token, Some(json!({}))).await;
            assert_eq!(
                r.status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} with {token:?}"
            );
        }
    }
}

// ===========================================================================
// 3. Staff roles & management
// ===========================================================================

#[sqlx::test]
async fn staff_rank_rules(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let (sub_admin_id, sub_admin) = app.create_staff("sub_admin").await;
    let (_, manager) = app.create_staff("account_manager").await;
    let new = |role: &str| json!({ "email": format!("x-{}@p.test", Uuid::new_v4()), "name": "X", "role": role });

    // Sub-admins can create account managers, but not sub-admins or owners.
    assert_eq!(
        app.admin(
            "POST",
            "/admin/staff",
            Some(&sub_admin),
            Some(new("account_manager"))
        )
        .await
        .status,
        StatusCode::CREATED
    );
    assert_eq!(
        app.admin(
            "POST",
            "/admin/staff",
            Some(&sub_admin),
            Some(new("sub_admin"))
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.admin("POST", "/admin/staff", Some(&sub_admin), Some(new("owner")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Account managers can't manage staff at all.
    assert_eq!(
        app.admin(
            "POST",
            "/admin/staff",
            Some(&manager),
            Some(new("account_manager"))
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.admin("GET", "/admin/staff", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // A sub-admin can't promote someone to sub-admin, or touch the owner.
    let owner_id = app.as_owner("GET", "/admin/me", None).await.body["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = app
        .admin(
            "PATCH",
            &format!("/admin/staff/{owner_id}"),
            Some(&sub_admin),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Nobody can change their own role.
    let r = app
        .admin(
            "PATCH",
            &format!("/admin/staff/{sub_admin_id}"),
            Some(&sub_admin),
            Some(json!({ "role": "owner" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Duplicate email.
    let dup = json!({ "email": OWNER_EMAIL, "name": "X", "role": "account_manager" });
    assert_eq!(
        app.as_owner("POST", "/admin/staff", Some(dup)).await.status,
        StatusCode::CONFLICT
    );

    let list = app.as_owner("GET", "/admin/staff", None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(
        list.body[0].get("password_hash").is_none(),
        "hashes must never be returned"
    );
}

#[sqlx::test]
async fn deactivating_staff_ends_their_sessions(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let (id, token) = app.create_staff("sub_admin").await;
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&token), None)
            .await
            .status,
        StatusCode::OK
    );

    let r = app
        .as_owner(
            "PATCH",
            &format!("/admin/staff/{id}"),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&token), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn audit_log_records_actions_and_is_restricted(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let (_, manager) = app.create_staff("account_manager").await;

    let r = app.as_owner("GET", "/admin/audit-log", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let actions: Vec<&str> = r
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for expected in [
        "client.create",
        "topup.create",
        "api_key.create",
        "staff.create",
        "staff.login",
    ] {
        assert!(
            actions.contains(&expected),
            "missing {expected} in {actions:?}"
        );
    }
    assert_eq!(
        app.admin("GET", "/admin/audit-log", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Filters, with names for people and companies.
    let r = app
        .as_owner(
            "GET",
            &format!("/admin/audit-log?client_id={}&action=topup", company.id),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let entries = r.body.as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["action"], "topup.create");
    assert_eq!(entries[0]["client_name"], "Acme");
    assert!(entries[0]["actor_name"].is_string(), "{entries:?}");
    // "_" and "%" in the filter are literal, not wildcards.
    let r = app
        .as_owner("GET", "/admin/audit-log?action=to%25", None)
        .await;
    assert_eq!(r.body.as_array().unwrap().len(), 0);
    // Older pages.
    let newest = app.as_owner("GET", "/admin/audit-log?limit=1", None).await;
    let first_id = newest.body[0]["id"].as_i64().unwrap();
    let older = app
        .as_owner(
            "GET",
            &format!("/admin/audit-log?before_id={first_id}"),
            None,
        )
        .await;
    assert!(older
        .body
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["id"].as_i64().unwrap() < first_id));

    // The staff list shows two-factor status and assigned companies.
    let staff = app.as_owner("GET", "/admin/staff", None).await;
    assert_eq!(staff.status, StatusCode::OK, "{:?}", staff.body);
    let listed = staff.body.as_array().unwrap();
    assert!(listed
        .iter()
        .all(|s| s["two_factor_enabled"].is_boolean() && s["client_ids"].is_array()));
}

// ===========================================================================
// 4. Account managers only see their own companies
// ===========================================================================

#[sqlx::test]
async fn account_managers_are_scoped_to_assigned_companies(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let mine = app.create_company("Mine").await;
    let other = app.create_company("Other").await;
    let (manager_id, manager) = app.create_staff("account_manager").await;

    assert!(app
        .admin("GET", "/admin/clients", Some(&manager), None)
        .await
        .body
        .as_array()
        .unwrap()
        .is_empty());

    let assign = format!("/admin/staff/{manager_id}/clients/{}", mine.id);
    assert_eq!(
        app.as_owner("PUT", &assign, None).await.status,
        StatusCode::OK
    );

    let list = app
        .admin("GET", "/admin/clients", Some(&manager), None)
        .await;
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    assert_eq!(list.body[0]["id"], mine.id);

    assert_eq!(
        app.admin(
            "GET",
            &format!("/admin/clients/{}", mine.id),
            Some(&manager),
            None
        )
        .await
        .status,
        StatusCode::OK
    );
    // The other company looks like it doesn't exist.
    assert_eq!(
        app.admin(
            "GET",
            &format!("/admin/clients/{}", other.id),
            Some(&manager),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.admin(
            "GET",
            &format!("/admin/clients/{}/users", other.id),
            Some(&manager),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // They can help with users in their company...
    let r = app
        .admin(
            "POST",
            &format!("/admin/clients/{}/users", mine.id),
            Some(&manager),
            Some(json!({ "email": "helper@mine.test", "name": "Helper", "role": "viewer" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    // ...but can't add credits or suspend companies.
    let topup = json!({ "channel": "sms", "credits": 10, "amount_paid_cents": 1, "payment_reference": "X1" });
    assert_eq!(
        app.admin(
            "POST",
            &format!("/admin/clients/{}/topups", mine.id),
            Some(&manager),
            Some(topup)
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.admin(
            "PATCH",
            &format!("/admin/clients/{}", mine.id),
            Some(&manager),
            Some(json!({ "is_active": false }))
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // Unassigning removes access.
    assert_eq!(
        app.as_owner("DELETE", &assign, None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        app.admin(
            "GET",
            &format!("/admin/clients/{}", mine.id),
            Some(&manager),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.as_owner("DELETE", &assign, None).await.status,
        StatusCode::NOT_FOUND
    );

    // Only account managers can be assigned.
    let (sub_admin_id, _) = app.create_staff("sub_admin").await;
    let r = app
        .as_owner(
            "PUT",
            &format!("/admin/staff/{sub_admin_id}/clients/{}", mine.id),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

// ===========================================================================
// 5. Company management by staff
// ===========================================================================

#[sqlx::test]
async fn create_company_validates_input(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let base = json!({ "name": "Acme", "contact_email": "a@b.com", "owner_name": "Boss", "owner_email": "boss@b.com" });
    let with = |field: &str, value: Value| {
        let mut body = base.clone();
        body[field] = value;
        body
    };
    for body in [
        with("name", json!("")),
        with("contact_email", json!("nope")),
        with("owner_email", json!("nope")),
        with("owner_name", json!("")),
        with("sender_id", json!("HAS SPACES")),
        with("sender_id", json!("WAYTOOLONGSENDER")),
    ] {
        assert_eq!(
            app.as_owner("POST", "/admin/clients", Some(body.clone()))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert_eq!(
        app.as_owner("POST", "/admin/clients", Some(base.clone()))
            .await
            .status,
        StatusCode::CREATED
    );
    // Same owner email again.
    assert_eq!(
        app.as_owner("POST", "/admin/clients", Some(base))
            .await
            .status,
        StatusCode::CONFLICT
    );
}

#[sqlx::test]
async fn sql_injection_text_is_stored_harmlessly(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let evil = "Robert'); DROP TABLE clients; --";
    let r = app
        .as_owner("POST", "/admin/clients", Some(json!({ "name": evil, "contact_email": "a@b.com", "owner_name": "B", "owner_email": "b@b.com" })))
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let list = app.as_owner("GET", "/admin/clients", None).await;
    assert_eq!(list.body[0]["name"], evil);
}

#[sqlx::test]
async fn top_up_rules(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let url = format!("/admin/clients/{}/topups", company.id);
    let body = |credits: i64, reference: &str, channel: &str| json!({ "channel": channel, "credits": credits, "amount_paid_cents": 5000, "payment_reference": reference });

    let r = app
        .as_owner("POST", &url, Some(body(500, "PAY-1", "sms")))
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.body["new_balance"], 500);

    assert_eq!(
        app.as_owner("POST", &url, Some(body(500, "PAY-1", "sms")))
            .await
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        500,
        "duplicate payment not credited"
    );
    assert_eq!(
        app.as_owner("POST", &url, Some(body(0, "PAY-2", "sms")))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.as_owner("POST", &url, Some(body(-5, "PAY-3", "sms")))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.as_owner("POST", &url, Some(body(10, "PAY-4", "fax")))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let missing = format!("/admin/clients/{}/topups", Uuid::new_v4());
    assert_eq!(
        app.as_owner("POST", &missing, Some(body(10, "PAY-5", "sms")))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    app.as_owner("POST", &url, Some(body(70, "PAY-6", "email")))
        .await;
    assert_eq!(app.balance(&company.id, Channel::Email).await, 70);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 500);

    // Sub-admins may record top-ups too.
    let (_, sub_admin) = app.create_staff("sub_admin").await;
    assert_eq!(
        app.admin(
            "POST",
            &url,
            Some(&sub_admin),
            Some(body(1, "PAY-7", "sms"))
        )
        .await
        .status,
        StatusCode::CREATED
    );
}

#[sqlx::test]
async fn company_page_shows_balances_usage_and_transactions(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let sent = app.send_sms(&company.key, &["+254712000001"], "hi").await;
    assert_eq!(sent.status, StatusCode::ACCEPTED, "{:?}", sent.body);

    let r = app
        .as_owner("GET", &format!("/admin/clients/{}", company.id), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["name"], "Acme");
    assert_eq!(r.body["sms_credits"], 99);
    assert_eq!(r.body["billing_mode"], "prepaid");
    assert!(r.body["account_number"].as_str().unwrap().starts_with("ST"));
    assert!(r.body["send_rate_per_second"].is_null());
    assert_eq!(r.body["usage_30d"][0]["channel"], "sms");
    assert_eq!(r.body["usage_30d"][0]["messages"], 1);
    assert_eq!(r.body["paid_30d_cents"], 1000);
    let kinds: Vec<&str> = r.body["recent_transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["debit", "topup"]);
}

#[sqlx::test]
async fn staff_can_find_messages_to_a_number(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let sent = app.send_sms(&company.key, &["+254712345678"], "hi").await;
    assert_eq!(sent.status, StatusCode::ACCEPTED, "{:?}", sent.body);

    // Typed the local way, found the international way.
    let r = app
        .as_owner("GET", "/admin/messages?recipient=0712%20345%20678", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["recipient"], "+254712345678");
    let found = r.body["messages"].as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["client_name"], "Acme");
    assert_eq!(found[0]["channel"], "sms");

    // Account managers only see their own companies.
    let (_, manager) = app.create_staff("account_manager").await;
    let r = app
        .admin(
            "GET",
            "/admin/messages?recipient=%2B254712345678",
            Some(&manager),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 0);

    let r = app
        .as_owner("GET", "/admin/messages?recipient=hello", None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn suspend_and_reactivate_company(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let url = format!("/admin/clients/{}", company.id);

    assert_eq!(
        app.as_owner("PATCH", &url, Some(json!({ "is_active": false })))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.key), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.owner), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    assert_eq!(
        app.as_owner("PATCH", &url, Some(json!({ "is_active": true })))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.key), None)
            .await
            .status,
        StatusCode::OK
    );

    let missing = format!("/admin/clients/{}", Uuid::new_v4());
    assert_eq!(
        app.as_owner("PATCH", &missing, Some(json!({ "is_active": false })))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.as_owner("GET", &missing, None).await.status,
        StatusCode::NOT_FOUND
    );
}

// ===========================================================================
// 6. Company users & roles
// ===========================================================================

#[sqlx::test]
async fn me_shows_role_and_permissions(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    let r = app
        .public("GET", "/v1/me", Some(&company.owner), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["actor"]["type"], "user");
    assert_eq!(r.body["actor"]["role"], "owner");
    assert_eq!(r.body["permissions"].as_array().unwrap().len(), 19);

    let r = app.public("GET", "/v1/me", Some(&company.key), None).await;
    assert_eq!(r.body["actor"]["type"], "api_key");
    assert!(!r.body["permissions"]
        .as_array()
        .unwrap()
        .contains(&json!("users:manage")));
}

#[sqlx::test]
async fn each_role_can_do_exactly_its_job(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;

    let (_, admin) = app.add_member(&company, "admin").await;
    let (_, developer) = app.add_member(&company, "developer").await;
    let (_, billing) = app.add_member(&company, "billing").await;
    let (_, sender) = app.add_member(&company, "sender").await;
    let (_, viewer) = app.add_member(&company, "viewer").await;

    let sms = async |token: &str| app.send_sms(token, &["+447700900001"], "hi").await;
    for (token, allowed) in [
        (&admin, true),
        (&developer, true),
        (&sender, true),
        (&billing, false),
        (&viewer, false),
    ] {
        let expected = if allowed {
            StatusCode::ACCEPTED
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(sms(token).await.status, expected);
    }

    let tx = async |token: &str| {
        app.public("GET", "/v1/account/transactions", Some(token), None)
            .await
    };
    for (token, allowed) in [
        (&admin, true),
        (&billing, true),
        (&developer, false),
        (&sender, false),
        (&viewer, false),
    ] {
        let expected = if allowed {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(tx(token).await.status, expected);
    }

    let keys = async |token: &str| app.public("GET", "/v1/api-keys", Some(token), None).await;
    for (token, allowed) in [
        (&admin, true),
        (&developer, true),
        (&billing, false),
        (&sender, false),
        (&viewer, false),
    ] {
        let expected = if allowed {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(keys(token).await.status, expected);
    }

    // Everyone can see the account and notifications.
    for token in [&admin, &developer, &billing, &sender, &viewer] {
        assert_eq!(
            app.public("GET", "/v1/account", Some(token), None)
                .await
                .status,
            StatusCode::OK
        );
        assert_eq!(
            app.public("GET", "/v1/account/notifications", Some(token), None)
                .await
                .status,
            StatusCode::OK
        );
    }

    // A forbidden response names the missing permission.
    let r = sms(&viewer).await;
    assert!(r.body["error"].as_str().unwrap().contains("sms:send"));
}

#[sqlx::test]
async fn user_management_rank_rules(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (admin_id, admin) = app.add_member(&company, "admin").await;
    let (dev_id, developer) = app.add_member(&company, "developer").await;
    let new = |role: &str| json!({ "email": format!("u-{}@c.test", Uuid::new_v4()), "name": "U", "role": role });

    // Admin can add developers but not admins or owners.
    assert_eq!(
        app.public("POST", "/v1/users", Some(&admin), Some(new("viewer")))
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        app.public("POST", "/v1/users", Some(&admin), Some(new("admin")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public("POST", "/v1/users", Some(&admin), Some(new("owner")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Developers can't manage users at all; API keys never can.
    assert_eq!(
        app.public("POST", "/v1/users", Some(&developer), Some(new("viewer")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public("GET", "/v1/users", Some(&company.key), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Admin can't demote/deactivate another admin or promote a developer to admin.
    let r = app
        .public(
            "PATCH",
            &format!("/v1/users/{admin_id}"),
            Some(&admin),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "can't change yourself");
    let r = app
        .public(
            "PATCH",
            &format!("/v1/users/{dev_id}"),
            Some(&admin),
            Some(json!({ "role": "admin" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Role change applies immediately: developer becomes viewer and can no longer send.
    let r = app
        .public(
            "PATCH",
            &format!("/v1/users/{dev_id}"),
            Some(&admin),
            Some(json!({ "role": "viewer" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.public("GET", "/v1/me", Some(&developer), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "sessions were ended"
    );

    // Invalid input.
    let bad = json!({ "email": "not-an-email", "name": "U", "role": "viewer" });
    assert_eq!(
        app.public("POST", "/v1/users", Some(&company.owner), Some(bad))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let bad_role = json!({ "email": "z@c.test", "name": "U", "role": "superuser" });
    assert_eq!(
        app.public("POST", "/v1/users", Some(&company.owner), Some(bad_role))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let list = app
        .public("GET", "/v1/users", Some(&company.owner), None)
        .await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(list.body[0].get("password_hash").is_none());
}

#[sqlx::test]
async fn deactivated_users_lose_access(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (id, sender) = app.add_member(&company, "sender").await;

    let r = app
        .public(
            "PATCH",
            &format!("/v1/users/{id}"),
            Some(&company.owner),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.public("GET", "/v1/me", Some(&sender), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn companies_cannot_touch_each_others_users(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let a = app.create_company("A").await;
    let b = app.create_company("B").await;
    let (b_user, _) = app.add_member(&b, "viewer").await;

    let r = app
        .public(
            "PATCH",
            &format!("/v1/users/{b_user}"),
            Some(&a.owner),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let list = app.public("GET", "/v1/users", Some(&a.owner), None).await;
    assert_eq!(list.body.as_array().unwrap().len(), 1, "only A's own owner");
}

#[sqlx::test]
async fn user_login_logout_and_password_change(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    let r = app
        .public(
            "POST",
            "/v1/auth/login",
            None,
            Some(json!({ "email": "nobody@x.com", "password": "whatever-whatever" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = app
        .public("POST", "/v1/auth/change-password", Some(&company.owner),
                Some(json!({ "current_password": "wrong-wrong-wrong", "new_password": "new passphrase here" })))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // API keys can't log out or change passwords.
    assert_eq!(
        app.public("POST", "/v1/auth/logout", Some(&company.key), None)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let r = app
        .public(
            "POST",
            "/v1/auth/change-password",
            Some(&company.key),
            Some(json!({ "current_password": "x", "new_password": "new passphrase here" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    assert_eq!(
        app.public("POST", "/v1/auth/logout", Some(&company.owner), None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public("GET", "/v1/me", Some(&company.owner), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

// ===========================================================================
// 7. API keys & scopes
// ===========================================================================

#[sqlx::test]
async fn api_key_scopes_are_enforced(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.top_up(&company.id, "email", 10).await;

    let r = app
        .public(
            "POST",
            "/v1/api-keys",
            Some(&company.owner),
            Some(json!({ "name": "receipts", "scopes": ["email:send"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let email_only = r.body["api_key"].as_str().unwrap().to_string();

    assert_eq!(
        app.send_sms(&email_only, &["+447700900001"], "hi")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&email_only),
            Some(json!({ "to": ["a@b.com"], "subject": "Receipt", "body": "Thanks" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(
        app.public("GET", "/v1/account/transactions", Some(&email_only), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn api_keys_cannot_escalate_privileges(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (_, developer) = app.add_member(&company, "developer").await;
    let create = async |token: &str, scopes: Value| {
        app.public(
            "POST",
            "/v1/api-keys",
            Some(token),
            Some(json!({ "name": "k", "scopes": scopes })),
        )
        .await
    };

    // Keys can never manage users or keys.
    assert_eq!(
        create(&company.owner, json!(["users:manage"])).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        create(&company.owner, json!(["api_keys:manage"]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // A developer can't grant what they don't have (billing data).
    assert_eq!(
        create(&developer, json!(["transactions:read"]))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        create(&developer, json!(["sms:send"])).await.status,
        StatusCode::CREATED
    );
    // Keys can't create keys.
    assert_eq!(
        create(&company.key, json!(["sms:send"])).await.status,
        StatusCode::FORBIDDEN
    );
    // Empty, unknown or nameless.
    assert_eq!(
        create(&company.owner, json!([])).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        create(&company.owner, json!(["everything"])).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let r = app
        .public(
            "POST",
            "/v1/api-keys",
            Some(&company.owner),
            Some(json!({ "name": "", "scopes": ["sms:send"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn api_keys_list_and_revoke(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;

    let list = app
        .public("GET", "/v1/api-keys", Some(&company.owner), None)
        .await;
    assert_eq!(list.status, StatusCode::OK);
    let keys = list.body.as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert!(
        keys[0].get("key_hash").is_none(),
        "hashes are never returned"
    );
    assert!(
        keys[0].get("api_key").is_none(),
        "keys are only shown at creation"
    );
    let key_id = keys[0]["id"].as_str().unwrap().to_string();

    // Another company can't revoke it.
    assert_eq!(
        app.public(
            "DELETE",
            &format!("/v1/api-keys/{key_id}"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.key), None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public(
            "DELETE",
            &format!("/v1/api-keys/{key_id}"),
            Some(&company.owner),
            None
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.key), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.public(
            "DELETE",
            &format!("/v1/api-keys/{key_id}"),
            Some(&company.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn wrong_keys_lock_out_the_caller(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.failed_auth_per_minute = 3.0;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let company = app.create_company("Acme").await;

    for _ in 0..3 {
        assert_eq!(
            app.public("GET", "/v1/account", Some("sk_guess"), None)
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        app.public("GET", "/v1/account", Some("sk_guess"), None)
            .await
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        app.public("GET", "/v1/account", Some(&company.key), None)
            .await
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[sqlx::test]
async fn companies_are_rate_limited(pool: PgPool) {
    let mut config = Config::test_defaults();
    // Refills so slowly (one request per ~17 minutes) that a slow machine
    // can't earn a token back mid-test.
    config.rate_limit_per_second = 0.001;
    config.rate_limit_burst = 4.0; // company creation itself uses one request (key creation)
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let a = app.create_company("A").await;
    let b = app.create_company("B").await;

    let mut statuses = Vec::new();
    for _ in 0..5 {
        statuses.push(app.public("GET", "/v1/account", Some(&a.key), None).await);
    }
    let limited = statuses
        .iter()
        .find(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .expect("should hit the limit");
    assert_eq!(limited.headers["retry-after"], "1");
    // One noisy company doesn't affect another.
    assert_eq!(
        app.public("GET", "/v1/account", Some(&b.key), None)
            .await
            .status,
        StatusCode::OK
    );
}

#[sqlx::test]
async fn company_endpoints_require_authentication(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let id = Uuid::new_v4();
    let endpoints = [
        ("GET", "/v1/me".to_string()),
        ("POST", "/v1/auth/logout".to_string()),
        ("POST", "/v1/auth/change-password".to_string()),
        ("GET", "/v1/users".to_string()),
        ("POST", "/v1/users".to_string()),
        ("PATCH", format!("/v1/users/{id}")),
        ("GET", "/v1/api-keys".to_string()),
        ("POST", "/v1/api-keys".to_string()),
        ("DELETE", format!("/v1/api-keys/{id}")),
        ("GET", "/v1/account".to_string()),
        ("PUT", "/v1/account/alerts".to_string()),
        ("GET", "/v1/account/transactions".to_string()),
        ("GET", "/v1/account/notifications".to_string()),
        ("POST", "/v1/sms".to_string()),
        ("POST", "/v1/email".to_string()),
        ("GET", format!("/v1/batches/{id}")),
    ];
    for (method, uri) in endpoints {
        for token in [None, Some("sk_doesnotexist"), Some("us_doesnotexist")] {
            let r = app.public(method, &uri, token, Some(json!({}))).await;
            assert_eq!(
                r.status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} with {token:?}"
            );
        }
    }
}

// ===========================================================================
// 8. Account endpoints
// ===========================================================================

#[sqlx::test]
async fn account_details_and_alert_settings(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 1000).await;

    let r = app
        .public("GET", "/v1/account", Some(&company.key), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["sms_credits"], 1000);

    let r = app
        .public(
            "PUT",
            "/v1/account/alerts",
            Some(&company.owner),
            Some(json!({ "sms_warning_at": 1000, "sms_critical_at": 200 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["sms_warning_at"], 1000);
    assert_eq!(
        r.body["email_warning_at"], 500,
        "unchanged fields keep their value"
    );

    for bad in [
        json!({ "sms_warning_at": 100, "sms_critical_at": 100 }),
        json!({ "sms_critical_at": -1 }),
    ] {
        assert_eq!(
            app.public("PUT", "/v1/account/alerts", Some(&company.owner), Some(bad))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
    }
    // Keys can't change settings.
    let r = app
        .public(
            "PUT",
            "/v1/account/alerts",
            Some(&company.key),
            Some(json!({ "sms_warning_at": 9 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn transactions_and_notifications_lists(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    app.send_sms(&company.key, &["+447700900001"], "hello")
        .await;

    let r = app
        .public("GET", "/v1/account/transactions", Some(&company.key), None)
        .await;
    let rows = r.body.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["kind"], "debit");
    assert_eq!(rows[0]["balance_after"], 99);
    assert_eq!(rows[1]["kind"], "topup");

    assert_eq!(
        app.public(
            "GET",
            "/v1/account/transactions?limit=1",
            Some(&company.key),
            None
        )
        .await
        .body
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        app.public(
            "GET",
            "/v1/account/transactions?limit=5000",
            Some(&company.key),
            None
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public(
            "GET",
            "/v1/account/transactions?limit=abc",
            Some(&company.key),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );

    let r = app
        .public("GET", "/v1/account/notifications", Some(&company.key), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.as_array().unwrap().is_empty());
}

// ===========================================================================
// 9. Sending SMS
// ===========================================================================

#[sqlx::test]
async fn send_sms_charges_per_segment(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;

    let r = app
        .send_sms(
            &company.key,
            &["+447700900001", "+14155550123"],
            &"a".repeat(161),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["credits_per_message"], 2);
    assert_eq!(r.body["credits_charged"], 4);
    assert_eq!(r.body["balance_after"], 96);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'queued'")
            .await,
        2
    );
}

#[sqlx::test]
async fn send_sms_validation(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100_000).await;

    let too_many: Vec<String> = (0..10_001).map(|i| format!("+4477009{i:05}")).collect();
    let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
    let cases: Vec<(Vec<&str>, String)> = vec![
        (vec!["+447700900001"], "".into()),
        (vec!["+447700900001"], "   ".into()),
        (vec!["+447700900001"], "a".repeat(1_601)),
        (vec!["+447700900001"], "bad\0char".into()),
        (vec!["0612345678"], "hi".into()),
        (vec!["+447700900001", "hello"], "hi".into()),
        (vec![], "hi".into()),
        (too_many, "hi".into()),
    ];
    for (to, message) in cases {
        assert_eq!(
            app.send_sms(&company.key, &to, &message).await.status,
            StatusCode::BAD_REQUEST,
            "to={} msg={message:?}",
            to.len()
        );
    }
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 100_000);
    assert_eq!(app.count("SELECT COUNT(*) FROM messages").await, 0);
}

#[sqlx::test]
async fn kenyan_numbers_typed_locally_are_accepted(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;

    let r = app
        .send_sms(&company.key, &["0712 345 678", "254110345678"], "hi")
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let mut stored: Vec<String> =
        sqlx::query_scalar("SELECT recipient FROM messages ORDER BY recipient")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    stored.sort();
    assert_eq!(stored, vec!["+254110345678", "+254712345678"]);

    // Contacts too.
    let r = app
        .public(
            "POST",
            "/v1/contacts",
            Some(&company.owner),
            Some(json!({ "name": "Amina", "phone": "0700000004" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["phone"], "+254700000004");
}

#[sqlx::test]
async fn send_sms_without_enough_credits_changes_nothing(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 5).await;

    let to: Vec<String> = (0..10).map(|i| format!("+44770090000{i}")).collect();
    let to: Vec<&str> = to.iter().map(String::as_str).collect();
    let r = app.send_sms(&company.key, &to, "hi").await;

    assert_eq!(r.status, StatusCode::PAYMENT_REQUIRED);
    assert!(r.body["error"]
        .as_str()
        .unwrap()
        .contains("need 10, have 5"));
    // The numbers, so the portal can offer to buy exactly what's missing.
    assert_eq!(r.body["channel"], "sms");
    assert_eq!(r.body["needed"], 10);
    assert_eq!(r.body["available"], 5);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 5);
    assert_eq!(app.count("SELECT COUNT(*) FROM messages").await, 0);
    assert_eq!(app.count("SELECT COUNT(*) FROM batches").await, 0);
}

#[sqlx::test]
async fn duplicate_recipients_are_charged_once(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let r = app
        .send_sms(
            &company.key,
            &["+447700900001", "+44 7700 900001", "+447700900001"],
            "hi",
        )
        .await;
    assert_eq!(r.body["messages"], 1);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
}

#[sqlx::test]
async fn idempotency_key_prevents_double_sending(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;

    let body = json!({ "to": ["+447700900001", "+447700900002"], "message": "hi" });
    let request = |idem: &str| {
        build(
            "POST",
            "/v1/sms",
            Some(&company.key),
            Some(&body),
            &[("idempotency-key", idem)],
        )
    };

    let first = send(&app.public, request("order-42")).await;
    let again = send(&app.public, request("order-42")).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    assert_eq!(again.body["status"], "already_accepted");
    assert_eq!(again.body["batch_id"], first.body["batch_id"]);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 8);

    assert_eq!(
        send(&app.public, request("order-43")).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 6);
    assert_eq!(
        send(&app.public, request(&"x".repeat(201))).await.status,
        StatusCode::BAD_REQUEST
    );
}

// ===========================================================================
// 10. Sending email
// ===========================================================================

#[sqlx::test]
async fn send_email_success_and_separate_balance(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let email = |to: Value| json!({ "to": to, "subject": "Receipt", "body": "Thanks!" });

    app.top_up(&company.id, "sms", 10).await;
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email(json!(["a@b.com"]))),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::PAYMENT_REQUIRED,
        "SMS credits can't pay for email"
    );

    app.top_up(&company.id, "email", 10).await;
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email(json!([
                "A@Example.com",
                "a@example.com",
                "b@example.org"
            ]))),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(r.body["messages"], 2);
    assert_eq!(app.balance(&company.id, Channel::Email).await, 8);
}

#[sqlx::test]
async fn send_email_validation_and_header_injection(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "email", 10).await;

    for body in [
        json!({ "to": ["a@example.com"], "subject": "Hi\r\nBcc: victim@example.com", "body": "x" }),
        json!({ "to": ["a@example.com"], "subject": "", "body": "x" }),
        json!({ "to": ["a@example.com"], "subject": "s".repeat(201), "body": "x" }),
        json!({ "to": ["a@example.com"], "subject": "Hi", "body": "" }),
        json!({ "to": ["a@example.com"], "subject": "Hi", "body": "bad\u{0}" }),
        json!({ "to": ["not-an-email"], "subject": "Hi", "body": "x" }),
        json!({ "to": ["a@example.com\r\nBcc: x@y.com"], "subject": "Hi", "body": "x" }),
        json!({ "to": [], "subject": "Hi", "body": "x" }),
    ] {
        assert_eq!(
            app.public("POST", "/v1/email", Some(&company.key), Some(body.clone()))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert_eq!(app.balance(&company.id, Channel::Email).await, 10);
}

// ===========================================================================
// 11. Batches & tenant isolation
// ===========================================================================

#[sqlx::test]
async fn batch_status_and_isolation_between_companies(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let a = app.create_company("A").await;
    let b = app.create_company("B").await;
    app.top_up(&a.id, "sms", 10).await;

    let sent = app
        .send_sms(&a.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    let url = format!("/v1/batches/{}", sent.body["batch_id"].as_str().unwrap());

    let r = app.public("GET", &url, Some(&a.key), None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["total"], 2);
    assert_eq!(r.body["queued"], 2);
    // What was sent, for the portal's message page.
    assert_eq!(r.body["channel"], "sms");
    assert_eq!(r.body["body"], "hi");
    assert!(r.body["subject"].is_null());
    assert_eq!(r.body["personalised"], false);

    assert_eq!(
        app.public("GET", &url, Some(&b.key), None).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.public("GET", &url, Some(&b.owner), None).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(app
        .public("GET", "/v1/account/transactions", Some(&b.key), None)
        .await
        .body
        .as_array()
        .unwrap()
        .is_empty());
}

// ===========================================================================
// 12. Background worker
// ===========================================================================

#[sqlx::test]
async fn worker_sends_queued_messages(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let sent = app
        .send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;

    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 2);
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 0);
    assert_eq!(
        worker::run_once(&app.state, Channel::Email).await.unwrap(),
        0
    );

    let url = format!("/v1/batches/{}", sent.body["batch_id"].as_str().unwrap());
    let r = app.public("GET", &url, Some(&company.key), None).await;
    assert_eq!(r.body["sent"], 2);
    assert_eq!(r.body["finished"], true);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 8);
}

#[sqlx::test]
async fn permanent_failures_are_refunded_once(pool: PgPool) {
    let app = TestApp::with(
        pool,
        Config::test_defaults(),
        SmsProvider::Failing {
            kind: FailureKind::Permanent,
        },
        EmailProvider::Console,
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let sent = app
        .send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;

    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 10);

    let url = format!("/v1/batches/{}", sent.body["batch_id"].as_str().unwrap());
    assert_eq!(
        app.public("GET", &url, Some(&company.key), None).await.body["failed"],
        2
    );
    let r = app
        .public("GET", "/v1/account/transactions", Some(&company.key), None)
        .await;
    assert_eq!(r.body[0]["kind"], "refund");
    assert_eq!(r.body[0]["amount"], 2);

    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        10,
        "never refunded twice"
    );
}

#[sqlx::test]
async fn temporary_failures_are_retried_then_refunded(pool: PgPool) {
    let app = TestApp::with(
        pool,
        Config::test_defaults(),
        SmsProvider::Failing {
            kind: FailureKind::Temporary,
        },
        EmailProvider::Console,
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001"], "hi").await;

    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'queued' AND attempts = 1")
            .await,
        1
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
    assert_eq!(
        worker::run_once(&app.state, Channel::Sms).await.unwrap(),
        0,
        "retry scheduled for later"
    );

    sqlx::query("UPDATE messages SET attempts = $1, next_attempt_at = now()")
        .bind(worker::MAX_ATTEMPTS - 1)
        .execute(&app.state.db)
        .await
        .unwrap();
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'failed'")
            .await,
        1
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 10);
}

#[sqlx::test]
async fn crashed_worker_messages_are_picked_up_again(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001"], "hi").await;

    sqlx::query("UPDATE messages SET status = 'sending', attempts = 1, next_attempt_at = now() - interval '1 second'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 1);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent'")
            .await,
        1
    );
}

// ===========================================================================
// 13. Low-balance alerts
// ===========================================================================

async fn unread_count(app: &TestApp, key: &str) -> i64 {
    app.public("GET", "/v1/account/notifications/unread", Some(key), None)
        .await
        .body["unread"]
        .as_i64()
        .unwrap()
}

#[sqlx::test]
async fn notifications_can_be_read_and_new_keys_are_announced(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    // A new API key is announced to the whole team.
    let r = app
        .public(
            "POST",
            "/v1/api-keys",
            Some(&company.owner),
            Some(json!({ "name": "website", "scopes": ["sms:send"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    for kind in ["invoice", "payment"] {
        sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, $2, 'x')")
            .bind(Uuid::parse_str(&company.id).unwrap())
            .bind(kind)
            .execute(&app.state.db)
            .await
            .unwrap();
    }
    assert_eq!(unread_count(&app, &company.key).await, 3);
    let list = app
        .public("GET", "/v1/account/notifications", Some(&company.key), None)
        .await;
    let security = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["kind"] == "security")
        .expect("security notice");
    assert!(security["message"].as_str().unwrap().contains("website"));
    assert!(security["read_at"].is_null());

    // Mark one read, then the rest.
    let one = security["id"].as_i64().unwrap();
    let r = app
        .public(
            "POST",
            "/v1/account/notifications/read",
            Some(&company.key),
            Some(json!({ "ids": [one] })),
        )
        .await;
    assert_eq!(r.body["marked"], 1, "{:?}", r.body);
    assert_eq!(unread_count(&app, &company.key).await, 2);
    let unread = app
        .public(
            "GET",
            "/v1/account/notifications?unread=true",
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(unread.body.as_array().unwrap().len(), 2);
    let r = app
        .public(
            "POST",
            "/v1/account/notifications/read",
            Some(&company.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.body["marked"], 2);
    assert_eq!(unread_count(&app, &company.key).await, 0);

    // Another company's notices are untouched.
    let other = app.create_company("Other").await;
    sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'invoice', 'y')")
        .bind(Uuid::parse_str(&other.id).unwrap())
        .execute(&app.state.db)
        .await
        .unwrap();
    app.public(
        "POST",
        "/v1/account/notifications/read",
        Some(&company.key),
        Some(json!({})),
    )
    .await;
    let r = app
        .public(
            "GET",
            "/v1/account/notifications/unread",
            Some(&other.key),
            None,
        )
        .await;
    assert_eq!(r.body["unread"], 1);
}

#[sqlx::test]
async fn low_balance_alerts_fire_once_per_level(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    alerts::check_all_clients(&app.state).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM notifications").await,
        0,
        "new companies aren't alerted"
    );

    app.top_up(&company.id, "sms", 1000).await;
    app.public(
        "PUT",
        "/v1/account/alerts",
        Some(&company.owner),
        Some(json!({ "sms_warning_at": 2000, "sms_critical_at": 50 })),
    )
    .await;
    alerts::check_all_clients(&app.state).await.unwrap();
    alerts::check_all_clients(&app.state).await.unwrap();

    let r = app
        .public("GET", "/v1/account/notifications", Some(&company.key), None)
        .await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
    assert_eq!(r.body[0]["kind"], "low_balance_warning");

    sqlx::query("UPDATE clients SET sms_credits = 10")
        .execute(&app.state.db)
        .await
        .unwrap();
    alerts::check_all_clients(&app.state).await.unwrap();
    alerts::check_all_clients(&app.state).await.unwrap();
    let r = app
        .public("GET", "/v1/account/notifications", Some(&company.key), None)
        .await;
    assert_eq!(r.body.as_array().unwrap().len(), 2);
    assert_eq!(r.body[0]["kind"], "low_balance_critical");
}

// ===========================================================================
// 14. Money safety under concurrency
// ===========================================================================

#[sqlx::test]
async fn concurrent_sends_never_overspend(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;

    // 20 requests at the SAME moment, each costing 10. Only 10 can afford it.
    let mut tasks = Vec::new();
    for n in 0..20 {
        let router = app.public.clone();
        let key = company.key.clone();
        tasks.push(tokio::spawn(async move {
            let to: Vec<String> = (0..10).map(|i| format!("+44770{n:02}000{i:02}")).collect();
            let body = json!({ "to": to, "message": "flash sale" });
            send(
                &router,
                build("POST", "/v1/sms", Some(&key), Some(&body), &[]),
            )
            .await
            .status
        }));
    }
    let (mut accepted, mut refused) = (0, 0);
    for task in tasks {
        match task.await.unwrap() {
            StatusCode::ACCEPTED => accepted += 1,
            StatusCode::PAYMENT_REQUIRED => refused += 1,
            other => panic!("unexpected status {other}"),
        }
    }
    assert_eq!((accepted, refused), (10, 10));
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
    assert_eq!(app.count("SELECT COUNT(*) FROM messages").await, 100);
    let ledger: i64 = sqlx::query_scalar(
        "SELECT SUM(amount)::bigint FROM credit_transactions WHERE channel = 'sms'",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(ledger, 0, "the ledger explains the balance exactly");
}

// ===========================================================================
// 15. Temporary passwords must be changed first
// ===========================================================================

#[sqlx::test]
async fn temporary_passwords_must_be_changed_first(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    // A new team member logs in with the temporary password...
    let email = format!("new-{}@company.test", Uuid::new_v4());
    let r = app
        .public(
            "POST",
            "/v1/users",
            Some(&company.owner),
            Some(json!({ "email": email, "name": "New", "role": "sender" })),
        )
        .await;
    let temporary = r.body["temporary_password"].as_str().unwrap().to_string();
    let token = app.user_login(&email, &temporary).await;

    // ...can see who they are, but nothing else until they change it.
    assert_eq!(
        app.public("GET", "/v1/me", Some(&token), None).await.status,
        StatusCode::OK
    );
    let r = app.public("GET", "/v1/account", Some(&token), None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body["error"]
        .as_str()
        .unwrap()
        .contains("temporary password"));

    let r = app
        .public(
            "POST",
            "/v1/auth/change-password",
            Some(&token),
            Some(json!({ "current_password": temporary, "new_password": "my own passphrase" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.public("GET", "/v1/account", Some(&token), None)
            .await
            .status,
        StatusCode::OK
    );

    // Same rule for staff.
    let staff_email = format!("am-{}@platform.test", Uuid::new_v4());
    let r = app
        .as_owner(
            "POST",
            "/admin/staff",
            Some(json!({ "email": staff_email, "name": "AM", "role": "account_manager" })),
        )
        .await;
    let staff_token = app
        .staff_login(&staff_email, r.body["temporary_password"].as_str().unwrap())
        .await;
    assert_eq!(
        app.admin("GET", "/admin/me", Some(&staff_token), None)
            .await
            .body["must_change_password"],
        true
    );
    assert_eq!(
        app.admin("GET", "/admin/clients", Some(&staff_token), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

// ===========================================================================
// 16. Staff two-factor login
// ===========================================================================

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn current_step() -> u64 {
    now_secs() / 30
}

/// The code an authenticator app would show for a given 30-second step.
fn code_at(secret: &str, step: u64) -> String {
    format!(
        "{:06}",
        totp::code_at_step(&totp::base32_decode(secret).unwrap(), step, 6)
    )
}

#[sqlx::test]
async fn staff_two_factor_login(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.require_staff_2fa = true;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;

    // Without 2FA set up, staff can't use the admin API.
    let r = app.as_owner("GET", "/admin/clients", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body["error"].as_str().unwrap().contains("two-factor"));

    // Set up: get a secret, prove the phone has it.
    let r = app.as_owner("POST", "/admin/auth/2fa/setup", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let secret = r.body["secret"].as_str().unwrap().to_string();
    assert!(r.body["otpauth_uri"]
        .as_str()
        .unwrap()
        .starts_with("otpauth://totp/"));
    let r = app
        .as_owner(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(json!({ "code": "000000" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "wrong code");
    let confirm_step = current_step();
    let r = app
        .as_owner(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(json!({ "code": code_at(&secret, confirm_step) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.as_owner("GET", "/admin/clients", None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        app.as_owner("POST", "/admin/auth/2fa/setup", None)
            .await
            .status,
        StatusCode::CONFLICT
    );

    // Logging in now needs the code.
    let login = |code: Option<String>| {
        let mut body = json!({ "email": OWNER_EMAIL, "password": OWNER_PASSWORD });
        if let Some(c) = code {
            body["code"] = json!(c);
        }
        app.admin("POST", "/admin/auth/login", None, Some(body))
    };
    let r = login(None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"], "two-factor code required");
    assert_eq!(
        login(Some("123456".into())).await.status,
        StatusCode::UNAUTHORIZED
    );
    // The code used to confirm can't be replayed; the next step's code works.
    assert_eq!(
        login(Some(code_at(&secret, confirm_step))).await.status,
        StatusCode::UNAUTHORIZED
    );
    let r = login(Some(code_at(&secret, confirm_step + 1))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    // ...but only once.
    assert_eq!(
        login(Some(code_at(&secret, confirm_step + 1))).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn lost_phone_two_factor_reset_by_a_senior(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let (id, token, enrolment) = app.create_staff_with_enrolment("sub_admin").await;
    let secret = app
        .admin(
            "POST",
            "/admin/auth/2fa/setup",
            Some(&token),
            Some(json!({ "enrolment_code": enrolment })),
        )
        .await
        .body["secret"]
        .as_str()
        .unwrap()
        .to_string();
    let r = app
        .admin(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(&token),
            Some(json!({ "code": code_at(&secret, current_step()) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    let r = app
        .as_owner(
            "PATCH",
            &format!("/admin/staff/{id}"),
            Some(json!({ "reset_two_factor": true })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // The reset hands out a NEW enrolment code; the old one is dead.
    let new_code = r.body["two_factor_enrolment_code"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new_code, enrolment);
    let me = app.as_owner("GET", "/admin/audit-log", None).await;
    assert!(me
        .body
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "staff.update" && e["details"]["reset_two_factor"] == true));
    let enabled: bool =
        sqlx::query_scalar("SELECT totp_enabled FROM staff_users WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(!enabled);

    // The reset logged them out. Someone with only their PASSWORD can't
    // attach a new phone; the new enrolment code is needed.
    let email: String = sqlx::query_scalar("SELECT email FROM staff_users WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let token = app.staff_login(&email, "staff-own-passphrase-1").await;
    let setup =
        |body: Option<Value>| app.admin("POST", "/admin/auth/2fa/setup", Some(&token), body);
    assert_eq!(setup(None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        setup(Some(json!({ "enrolment_code": enrolment })))
            .await
            .status,
        StatusCode::FORBIDDEN,
        "the code from before the reset no longer works"
    );
    assert_eq!(
        setup(Some(json!({ "enrolment_code": new_code })))
            .await
            .status,
        StatusCode::OK
    );
}

// ===========================================================================
// 17. M-Pesa top-ups
// ===========================================================================

const CALLBACK_SECRET: &str = "test-callback-secret-0123456789abcdef";

fn stk_callback(checkout_id: &str, result_code: i64, amount: i64, receipt: &str) -> Value {
    let mut cb = json!({ "Body": { "stkCallback": {
        "MerchantRequestID": "m-1", "CheckoutRequestID": checkout_id,
        "ResultCode": result_code, "ResultDesc": "result"
    }}});
    if result_code == 0 {
        cb["Body"]["stkCallback"]["CallbackMetadata"] = json!({ "Item": [
            { "Name": "Amount", "Value": amount }, { "Name": "MpesaReceiptNumber", "Value": receipt },
            { "Name": "PhoneNumber", "Value": 254712345678u64 } ]});
    }
    cb
}

async fn start_topup(app: &TestApp, token: &str, credits: i64) -> (String, String) {
    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(token),
            Some(json!({ "channel": "sms", "credits": credits, "phone": "0712345678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let payment_id = r.body["payment_id"].as_str().unwrap().to_string();
    let checkout: String =
        sqlx::query_scalar("SELECT checkout_request_id FROM mpesa_payments WHERE id = $1::uuid")
            .bind(&payment_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    (payment_id, checkout)
}

#[sqlx::test]
async fn mpesa_topup_end_to_end(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 1000, "phone": "+254 712 345 678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["amount_kes"], 800, "1,000 SMS at KES 0.80");
    let payment_id = r.body["payment_id"].as_str().unwrap().to_string();
    let checkout: String =
        sqlx::query_scalar("SELECT checkout_request_id FROM mpesa_payments WHERE id = $1::uuid")
            .bind(&payment_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        0,
        "nothing until M-Pesa confirms"
    );

    let url = format!("/webhooks/mpesa/{CALLBACK_SECRET}");
    let r = app
        .public(
            "POST",
            &url,
            None,
            Some(stk_callback(&checkout, 0, 800, "NLJ7RT61SV")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["ResultCode"], 0);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);

    let r = app
        .public(
            "GET",
            &format!("/v1/topups/mpesa/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "succeeded");
    assert_eq!(r.body["receipt_number"], "NLJ7RT61SV");

    // Safaricom often repeats callbacks: credited once only.
    app.public(
        "POST",
        &url,
        None,
        Some(stk_callback(&checkout, 0, 800, "NLJ7RT61SV")),
    )
    .await;
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    let r = app
        .public(
            "GET",
            "/v1/account/transactions",
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body[0]["kind"], "topup");
    assert_eq!(r.body[0]["amount_paid_cents"], 80_000);
    assert_eq!(r.body.as_array().unwrap().len(), 1);

    let list = app
        .public("GET", "/v1/topups/mpesa", Some(&company.owner), None)
        .await;
    assert_eq!(list.body.as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn mpesa_forged_callbacks_change_nothing(pool: PgPool) {
    // "Safaricom" says the payment was cancelled, whatever the callback claims.
    let failed = StkStatus::Failed {
        code: "1032".into(),
        description: "Request cancelled by user".into(),
    };
    let app = TestApp::with_mpesa(pool, MpesaGateway::simulated(failed)).await;
    let company = app.create_company("Acme").await;
    let (payment_id, checkout) = start_topup(&app, &company.owner, 1000).await;

    // Wrong secret: looks like any unknown URL.
    let r = app
        .public(
            "POST",
            "/webhooks/mpesa/guess",
            None,
            Some(stk_callback(&checkout, 0, 800, "FAKE1")),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Right secret, forged "success": checked with Safaricom, not credited.
    let r = app
        .public(
            "POST",
            &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
            None,
            Some(stk_callback(&checkout, 0, 800, "FAKE2")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/mpesa/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "failed");

    // Callback for a payment we never started: ignored.
    let r = app
        .public(
            "POST",
            &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
            None,
            Some(stk_callback("ws_CO_unknown", 0, 800, "FAKE3")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
}

#[sqlx::test]
async fn mpesa_forged_failure_cannot_cancel_a_real_payment(pool: PgPool) {
    let app = TestApp::new(pool).await; // "Safaricom" says: paid
    let company = app.create_company("Acme").await;
    let (_, checkout) = start_topup(&app, &company.owner, 1000).await;

    // A forged "cancelled" callback is checked too — and the real payment is credited.
    app.public(
        "POST",
        &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
        None,
        Some(stk_callback(&checkout, 1032, 0, "")),
    )
    .await;
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
}

#[sqlx::test]
async fn mpesa_lost_callback_is_reconciled(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (payment_id, _) = start_topup(&app, &company.owner, 500).await;

    assert_eq!(
        reconcile_once(&app.state).await.unwrap(),
        0,
        "too new to check yet"
    );
    sqlx::query("UPDATE mpesa_payments SET created_at = now() - interval '2 minutes'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(reconcile_once(&app.state).await.unwrap(), 1);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 500);
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/mpesa/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "succeeded");
    assert_eq!(
        reconcile_once(&app.state).await.unwrap(),
        0,
        "nothing pending"
    );
}

#[sqlx::test]
async fn mpesa_topup_rules_and_permissions(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (_, billing) = app.add_member(&company, "billing").await;
    let (_, sender) = app.add_member(&company, "sender").await;
    let topup = async |token: &str, body: Value| {
        app.public("POST", "/v1/topups/mpesa", Some(token), Some(body))
            .await
    };
    let ok = json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" });

    assert_eq!(
        topup(&billing, ok.clone()).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        topup(&sender, ok.clone()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        topup(&company.key, ok.clone()).await.status,
        StatusCode::FORBIDDEN,
        "keys can't spend money"
    );

    for bad in [
        json!({ "channel": "sms", "credits": 1000, "phone": "+447700900123" }), // not Safaricom
        json!({ "channel": "sms", "credits": 1, "phone": "0712345678" }), // KES 1, under the minimum
        json!({ "channel": "sms", "credits": 0, "phone": "0712345678" }),
        json!({ "channel": "sms", "credits": 100_000_000, "phone": "0712345678" }),
    ] {
        assert_eq!(
            topup(&company.owner, bad.clone()).await.status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    // Another company can't see this company's payments.
    let other = app.create_company("Other").await;
    let mine = app
        .public("GET", "/v1/topups/mpesa", Some(&company.owner), None)
        .await;
    let id = mine.body[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        app.public(
            "GET",
            &format!("/v1/topups/mpesa/{id}"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn mpesa_disabled_refuses_topups(pool: PgPool) {
    let app = TestApp::with_mpesa(pool, MpesaGateway::Disabled).await;
    let company = app.create_company("Acme").await;
    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

// ===========================================================================
// 18. Payment reliability: unknown outcomes, lost prompts, retries
// ===========================================================================

async fn payment_status(app: &TestApp, payment_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM mpesa_payments WHERE id = $1::uuid")
        .bind(payment_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

async fn backdate_payments(app: &TestApp, interval: &str) {
    sqlx::query(&format!(
        "UPDATE mpesa_payments SET created_at = now() - interval '{interval}'"
    ))
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[sqlx::test]
async fn mpesa_unknown_outcome_goes_to_staff_review(pool: PgPool) {
    // "Safaricom" never gives a final answer.
    let app = TestApp::with_mpesa(pool, MpesaGateway::simulated(StkStatus::Pending)).await;
    let company = app.create_company("Acme").await;
    let (payment_id, _) = start_topup(&app, &company.owner, 1000).await;

    backdate_payments(&app, "2 minutes").await;
    reconcile_once(&app.state).await.unwrap();
    assert_eq!(
        payment_status(&app, &payment_id).await,
        "pending",
        "not known yet is NOT failed"
    );

    backdate_payments(&app, "25 hours").await;
    reconcile_once(&app.state).await.unwrap();
    assert_eq!(payment_status(&app, &payment_id).await, "needs_review");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);

    // Staff see it, check the M-Pesa statement, and settle it with the receipt.
    let list = app.as_owner("GET", "/admin/payments/review", None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    let url = format!("/admin/payments/{payment_id}/resolve");
    let r = app
        .as_owner(
            "POST",
            &url,
            Some(json!({ "outcome": "paid", "note": "seen in statement" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "a receipt is required");
    // Two-person rule: the owner's "paid" is only a PROPOSAL.
    let r = app
        .as_owner("POST", &url, Some(json!({ "outcome": "paid", "receipt_number": "QK12ABC345", "note": "seen in statement" })))
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["awaiting_approval"], true);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        0,
        "no credits on one person's word"
    );
    let list = app.as_owner("GET", "/admin/payments/review", None).await;
    assert_eq!(list.body[0]["review_proposed_receipt"], "QK12ABC345");

    // The proposer can't approve their own proposal...
    let approve_url = format!("/admin/payments/{payment_id}/approve");
    let r = app
        .as_owner("POST", &approve_url, Some(json!({ "note": "me again" })))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // ...a different senior staff member can.
    let (_, sub_admin) = app.create_staff("sub_admin").await;
    let r = app
        .admin(
            "POST",
            &approve_url,
            Some(&sub_admin),
            Some(json!({ "note": "checked statement too" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    assert_eq!(
        app.admin(
            "POST",
            &approve_url,
            Some(&sub_admin),
            Some(json!({ "note": "twice" }))
        )
        .await
        .status,
        StatusCode::CONFLICT,
        "approved once only"
    );
    let r = app
        .as_owner(
            "POST",
            &url,
            Some(json!({ "outcome": "failed", "note": "again" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "can't resolve twice");

    let audit = app.as_owner("GET", "/admin/audit-log", None).await;
    assert!(audit
        .body
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "topup.mpesa_review_proposed"));
    assert!(audit
        .body
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "topup.mpesa_review_approved"));

    // Account managers can't settle payments.
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin("GET", "/admin/payments/review", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn mpesa_lost_prompt_is_recovered_from_its_callback(pool: PgPool) {
    // Every PIN prompt "times out": we never learn its Safaricom id.
    let app = TestApp::with_mpesa(
        pool,
        MpesaGateway::simulated_with_lost_pushes(StkStatus::Succeeded),
    )
    .await;
    let company = app.create_company("Acme").await;

    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" })),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::ACCEPTED,
        "an unknown outcome is not a failure"
    );
    let payment_id = r.body["payment_id"].as_str().unwrap().to_string();
    assert_eq!(payment_status(&app, &payment_id).await, "pending");

    // The customer did get the prompt and paid; the callback arrives with an id we've never seen.
    let r = app
        .public(
            "POST",
            &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
            None,
            Some(stk_callback("ws_CO_LOST_1", 0, 800, "QK99LOST01")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    assert_eq!(payment_status(&app, &payment_id).await, "succeeded");
    let outcome: String =
        sqlx::query_scalar("SELECT outcome FROM mpesa_callback_log ORDER BY id DESC LIMIT 1")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(outcome, "settled_lost_prompt");

    // A second lost prompt that never gets a callback goes to staff after 24 hours.
    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 2000, "phone": "0712345678" })),
        )
        .await;
    let second = r.body["payment_id"].as_str().unwrap().to_string();
    sqlx::query(
        "UPDATE mpesa_payments SET created_at = now() - interval '25 hours' WHERE id = $1::uuid",
    )
    .bind(&second)
    .execute(&app.state.db)
    .await
    .unwrap();
    reconcile_once(&app.state).await.unwrap();
    assert_eq!(payment_status(&app, &second).await, "needs_review");
}

#[sqlx::test]
async fn mpesa_retries_and_double_clicks_send_one_prompt(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let body = json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" });
    let request = |idem: Option<&str>, body: &Value| {
        let headers: Vec<(&str, &str)> = idem
            .map(|k| vec![("idempotency-key", k)])
            .unwrap_or_default();
        build(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(body),
            &headers,
        )
    };

    let first = send(&app.public, request(Some("buy-1"), &body)).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    let retry = send(&app.public, request(Some("buy-1"), &body)).await;
    assert_eq!(retry.status, StatusCode::OK);
    assert_eq!(retry.body["duplicate"], true);
    assert_eq!(retry.body["payment_id"], first.body["payment_id"]);

    // Same number, same amount, seconds later, no key: a double-click.
    assert_eq!(
        send(&app.public, request(None, &body)).await.status,
        StatusCode::CONFLICT
    );
    // A different amount is a different purchase.
    let other = json!({ "channel": "sms", "credits": 2000, "phone": "0712345678" });
    assert_eq!(
        send(&app.public, request(None, &other)).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(app.count("SELECT COUNT(*) FROM mpesa_payments").await, 2);
}

#[sqlx::test]
async fn mpesa_late_callback_fills_in_the_receipt(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let (payment_id, checkout) = start_topup(&app, &company.owner, 1000).await;

    // Settled by the reconciler first (no receipt number known yet).
    backdate_payments(&app, "2 minutes").await;
    reconcile_once(&app.state).await.unwrap();
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/mpesa/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "succeeded");
    assert_eq!(r.body["receipt_number"], Value::Null);

    // Then the callback turns up.
    app.public(
        "POST",
        &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
        None,
        Some(stk_callback(&checkout, 0, 800, "QK77LATE01")),
    )
    .await;
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/mpesa/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["receipt_number"], "QK77LATE01");
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        1000,
        "still credited once"
    );
}

// ===========================================================================
// 19. Secrets at rest, HTML email
// ===========================================================================

#[sqlx::test]
async fn two_factor_secrets_are_encrypted_at_rest(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let r = app.as_owner("POST", "/admin/auth/2fa/setup", None).await;
    let secret = r.body["secret"].as_str().unwrap().to_string();

    let stored: String =
        sqlx::query_scalar("SELECT totp_pending_secret FROM staff_users WHERE lower(email) = $1")
            .bind(OWNER_EMAIL)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(stored.starts_with("v1:"));
    assert!(
        !stored.contains(&secret),
        "the database never holds the readable secret"
    );

    let r = app
        .as_owner(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(json!({ "code": code_at(&secret, current_step()) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let active: String =
        sqlx::query_scalar("SELECT totp_secret FROM staff_users WHERE lower(email) = $1")
            .bind(OWNER_EMAIL)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(active.starts_with("v1:") && !active.contains(&secret));
}

#[sqlx::test]
async fn html_email_is_stored_and_sent(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "email", 10).await;

    let email = json!({ "to": ["a@example.com"], "subject": "Receipt", "body": "Thanks!", "html": "<p><b>Thanks!</b></p>" });
    let r = app
        .public("POST", "/v1/email", Some(&company.key), Some(email))
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let html: Option<String> = sqlx::query_scalar("SELECT body_html FROM batches LIMIT 1")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(html.as_deref(), Some("<p><b>Thanks!</b></p>"));

    assert_eq!(
        worker::run_once(&app.state, Channel::Email).await.unwrap(),
        1
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent'")
            .await,
        1
    );

    let bad = json!({ "to": ["a@example.com"], "subject": "x", "body": "x", "html": "  " });
    assert_eq!(
        app.public("POST", "/v1/email", Some(&company.key), Some(bad))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

// ===========================================================================
// 20. Third review: payment safety, enrolment codes, rotation, fairness
// ===========================================================================

#[sqlx::test]
async fn mpesa_ambiguous_lost_prompt_goes_to_review_not_to_a_guess(pool: PgPool) {
    // Every PIN prompt "times out", so no payment has a Safaricom id.
    let app = TestApp::with_mpesa(
        pool,
        MpesaGateway::simulated_with_lost_pushes(StkStatus::Succeeded),
    )
    .await;
    // Two DIFFERENT companies use the same phone for the same amount.
    let acme = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    let body = json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" });
    for company in [&acme, &other] {
        let r = app
            .public(
                "POST",
                "/v1/topups/mpesa",
                Some(&company.owner),
                Some(body.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    }

    // One payment arrives. Which company paid? We can't know.
    app.public(
        "POST",
        &format!("/webhooks/mpesa/{CALLBACK_SECRET}"),
        None,
        Some(stk_callback("ws_CO_AMBIG", 0, 800, "QK00AMBIG1")),
    )
    .await;
    assert_eq!(
        app.balance(&acme.id, Channel::Sms).await,
        0,
        "nobody is credited on a guess"
    );
    assert_eq!(app.balance(&other.id, Channel::Sms).await, 0);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM mpesa_payments WHERE status = 'needs_review'")
            .await,
        2
    );
    let outcome: String =
        sqlx::query_scalar("SELECT outcome FROM mpesa_callback_log ORDER BY id DESC LIMIT 1")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(outcome, "paid_ambiguous");
    let review = app.as_owner("GET", "/admin/payments/review", None).await;
    assert!(review.body[0]["result_desc"]
        .as_str()
        .unwrap()
        .contains("ws_CO_AMBIG"));
}

#[sqlx::test]
async fn mpesa_simultaneous_double_clicks_send_one_prompt(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let body = json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" });

    // Eight clicks at the same instant, each with its OWN Idempotency-Key
    // (so the key check can't catch them; only the lock can).
    let keys: Vec<String> = (0..8).map(|i| format!("click-{i}")).collect();
    let requests = keys.iter().map(|key| {
        let request = build(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(&body),
            &[("idempotency-key", key.as_str())],
        );
        send(&app.public, request)
    });
    let replies = futures::future::join_all(requests).await;

    let accepted = replies
        .iter()
        .filter(|r| r.status == StatusCode::ACCEPTED)
        .count();
    let refused = replies
        .iter()
        .filter(|r| r.status == StatusCode::CONFLICT)
        .count();
    assert_eq!((accepted, refused), (1, 7));
    assert_eq!(app.count("SELECT COUNT(*) FROM mpesa_payments").await, 1);
}

#[sqlx::test]
async fn staff_can_only_resolve_payments_in_review(pool: PgPool) {
    let app = TestApp::with_mpesa(pool, MpesaGateway::simulated(StkStatus::Pending)).await;
    let company = app.create_company("Acme").await;
    let (payment_id, _) = start_topup(&app, &company.owner, 1000).await;

    // Still pending: the callback and reconciler are working on it.
    for body in [
        json!({ "outcome": "paid", "receipt_number": "QK12ABC345", "note": "looks paid" }),
        json!({ "outcome": "failed", "note": "looks failed" }),
    ] {
        let r = app
            .as_owner(
                "POST",
                &format!("/admin/payments/{payment_id}/resolve"),
                Some(body),
            )
            .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.body);
    }
    assert_eq!(
        app.as_owner(
            "POST",
            &format!("/admin/payments/{}/resolve", Uuid::new_v4()),
            Some(json!({ "outcome": "failed", "note": "x" }))
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.as_owner(
            "POST",
            &format!("/admin/payments/{payment_id}/approve"),
            Some(json!({ "note": "x" }))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(payment_status(&app, &payment_id).await, "pending");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
}

#[sqlx::test]
async fn single_person_resolution_when_two_person_rule_is_off(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.require_two_person_approval = false;
    let app = TestApp::with_all(
        pool,
        config,
        SmsProvider::Console,
        EmailProvider::Console,
        MpesaGateway::simulated(StkStatus::Pending),
    )
    .await;
    let company = app.create_company("Acme").await;
    let (payment_id, _) = start_topup(&app, &company.owner, 1000).await;
    backdate_payments(&app, "25 hours").await;
    reconcile_once(&app.state).await.unwrap();

    let r = app
        .as_owner(
            "POST",
            &format!("/admin/payments/{payment_id}/resolve"),
            Some(json!({ "outcome": "paid", "receipt_number": "QK12ABC345", "note": "statement" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
}

#[sqlx::test]
async fn review_payments_still_settle_when_safaricom_answers_late(pool: PgPool) {
    let app = TestApp::new(pool).await; // "Safaricom" now says: paid
    let company = app.create_company("Acme").await;
    let (payment_id, _) = start_topup(&app, &company.owner, 1000).await;
    // As if it had gone to review after 24 hours without an answer.
    sqlx::query(
        "UPDATE mpesa_payments SET status = 'needs_review', created_at = now() - interval '2 days'",
    )
    .execute(&app.state.db)
    .await
    .unwrap();

    reconcile_once(&app.state).await.unwrap();
    assert_eq!(payment_status(&app, &payment_id).await, "succeeded");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);

    // Past 7 days, review payments are left to staff.
    let (second, _) = start_topup(&app, &company.owner, 2000).await;
    sqlx::query("UPDATE mpesa_payments SET status = 'needs_review', created_at = now() - interval '8 days' WHERE id = $1::uuid")
        .bind(&second)
        .execute(&app.state.db)
        .await
        .unwrap();
    reconcile_once(&app.state).await.unwrap();
    assert_eq!(payment_status(&app, &second).await, "needs_review");
}

#[sqlx::test]
async fn old_callback_bodies_are_redacted(pool: PgPool) {
    let app = TestApp::new(pool).await;
    sqlx::query(
        "INSERT INTO mpesa_callback_log (checkout_request_id, outcome, body, received_at) VALUES
         ('old', 'settled', '{\"phone\": \"254712345678\"}', now() - interval '91 days'),
         ('new', 'settled', '{\"phone\": \"254712345678\"}', now())",
    )
    .execute(&app.state.db)
    .await
    .unwrap();

    assert_eq!(redact_old_callbacks(&app.state).await.unwrap(), 1);
    assert_eq!(
        redact_old_callbacks(&app.state).await.unwrap(),
        0,
        "only once"
    );
    let old: (Value, bool) = sqlx::query_as(
        "SELECT body, redacted FROM mpesa_callback_log WHERE checkout_request_id = 'old'",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(old, (json!({ "redacted": true }), true));
    assert_eq!(
        app.count("SELECT COUNT(*) FROM mpesa_callback_log WHERE body::text LIKE '%2547%'")
            .await,
        1,
        "the recent one is kept for investigations"
    );
}

#[sqlx::test]
async fn new_staff_need_their_enrolment_code_to_set_up_two_factor(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let (id, token, enrolment) = app.create_staff_with_enrolment("account_manager").await;
    let setup =
        |body: Option<Value>| app.admin("POST", "/admin/auth/2fa/setup", Some(&token), body);

    assert_eq!(
        setup(None).await.status,
        StatusCode::FORBIDDEN,
        "password alone isn't enough"
    );
    assert_eq!(
        setup(Some(json!({ "enrolment_code": "en_wrong" })))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        setup(Some(json!({ "unexpected": 1 }))).await.status,
        StatusCode::BAD_REQUEST
    );
    let r = setup(Some(json!({ "enrolment_code": enrolment }))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let secret = r.body["secret"].as_str().unwrap().to_string();

    let stored_hash: Option<String> =
        sqlx::query_scalar("SELECT totp_enrolment_code_hash FROM staff_users WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(
        !stored_hash.unwrap().contains(&enrolment),
        "only a hash is stored"
    );

    let r = app
        .admin(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(&token),
            Some(json!({ "code": code_at(&secret, current_step()) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let cleared: Option<String> =
        sqlx::query_scalar("SELECT totp_enrolment_code_hash FROM staff_users WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(cleared, None, "the code is single-use");
}

#[sqlx::test]
async fn encryption_key_rotation_keeps_two_factor_working(pool: PgPool) {
    let app = TestApp::new(pool).await;
    // The owner turns on 2FA under the ORIGINAL key.
    let secret = app
        .as_owner("POST", "/admin/auth/2fa/setup", None)
        .await
        .body["secret"]
        .as_str()
        .unwrap()
        .to_string();
    let step = current_step();
    let r = app
        .as_owner(
            "POST",
            "/admin/auth/2fa/confirm",
            Some(json!({ "code": code_at(&secret, step) })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let before: String =
        sqlx::query_scalar("SELECT totp_secret FROM staff_users WHERE lower(email) = $1")
            .bind(OWNER_EMAIL)
            .fetch_one(&app.state.db)
            .await
            .unwrap();

    // Restart with a NEW key; the old one moves to "previous".
    let mut rotated = Config::test_defaults();
    rotated.secrets_previous_keys = vec![rotated.secrets_encryption_key.clone()];
    rotated.secrets_encryption_key = "ab".repeat(32);
    let state = AppState::with_providers(
        app.state.db.clone(),
        rotated,
        SmsProvider::Console,
        EmailProvider::Console,
    );
    let admin = routes::admin_router(state);

    let login = json!({ "email": OWNER_EMAIL, "password": OWNER_PASSWORD, "code": code_at(&secret, step + 1) });
    let r = send(
        &admin,
        build("POST", "/admin/auth/login", None, Some(&login), &[]),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "old secrets still work: {:?}",
        r.body
    );

    // ...and were re-encrypted under the new key on the way.
    let after: String =
        sqlx::query_scalar("SELECT totp_secret FROM staff_users WHERE lower(email) = $1")
            .bind(OWNER_EMAIL)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_ne!(before, after);
    let new_key_only =
        sms_email_platform::secrets::SecretBox::from_hex_key(&"ab".repeat(32)).unwrap();
    let owner_id: Uuid = sqlx::query_scalar("SELECT id FROM staff_users WHERE lower(email) = $1")
        .bind(OWNER_EMAIL)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        new_key_only
            .decrypt(&after, &owner_id.to_string())
            .as_deref(),
        Some(secret.as_str())
    );
}

#[sqlx::test]
async fn expired_leases_become_unknown_instead_of_resending(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.lease_expiry_policy = "mark_unknown".into();
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let r = app
        .send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    let batch_id = r.body["batch_id"].as_str().unwrap().to_string();

    // A worker took one message and died mid-send.
    sqlx::query(
        "UPDATE messages SET status = 'sending', attempts = 1, next_attempt_at = now() - interval '1 second'
         WHERE recipient = '+447700900001'",
    )
    .execute(&app.state.db)
    .await
    .unwrap();

    assert_eq!(
        worker::run_once(&app.state, Channel::Sms).await.unwrap(),
        1,
        "only the untouched one is sent"
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'unknown'")
            .await,
        1
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent'")
            .await,
        1
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        8,
        "it may have been delivered: no refund"
    );

    let r = app
        .public(
            "GET",
            &format!("/v1/batches/{batch_id}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.body["unknown"], 1);
    assert_eq!(r.body["finished"], true);
}

#[sqlx::test]
async fn a_big_batch_does_not_block_other_companies(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.client_send_rate = 1; // one message per second per company
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let big = app.create_company("Big").await;
    let small = app.create_company("Small").await;
    app.top_up(&big.id, "sms", 100).await;
    app.top_up(&small.id, "sms", 100).await;

    let recipients: Vec<String> = (0..20).map(|i| format!("+4477009{i:05}")).collect();
    let to: Vec<&str> = recipients.iter().map(String::as_str).collect();
    assert_eq!(
        app.send_sms(&big.key, &to, "hi").await.status,
        StatusCode::ACCEPTED
    );
    // Big's 20 messages are spread over ~20 seconds: only the first one or
    // two are due (two if this machine took over a second to get here).
    let first_run = worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert!((1..=3).contains(&first_run), "sent {first_run}");

    // Small sends one message just after: it goes straight to the front,
    // not behind Big's remaining ~19 seconds of messages.
    assert_eq!(
        app.send_sms(&small.key, &["+447700911111"], "hi")
            .await
            .status,
        StatusCode::ACCEPTED
    );
    let ahead: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM
            (SELECT max(next_attempt_at) FROM messages WHERE client_id = $1::uuid)
            - (SELECT next_attempt_at FROM messages WHERE client_id = $2::uuid))::float8",
    )
    .bind(&big.id)
    .bind(&small.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert!(
        ahead > 10.0,
        "Small should be well ahead of Big's last message ({ahead}s)"
    );
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    let small_sent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE client_id = $1::uuid AND status = 'sent'",
    )
    .bind(&small.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(small_sent, 1);

    // A second batch from Big queues AFTER its first one, not alongside it.
    app.send_sms(&big.key, &["+447700922222"], "again").await;
    let gap: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM
            (SELECT next_attempt_at
            FROM messages
            WHERE recipient = '+447700922222'
            AND client_id = $1::uuid
            AND status = 'queued')
            -
            (SELECT max(next_attempt_at)
            FROM messages
            WHERE recipient LIKE '+4477009000%'
            AND client_id = $1::uuid
            AND status = 'queued')
        )::float8",
    )
    .bind(&big.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();

    assert!(gap > 0.5, "second batch starts after the first: gap {gap}");
}

#[sqlx::test]
async fn staff_can_set_a_company_send_rate(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let url = format!("/admin/clients/{}", company.id);
    for bad in [0, -5, 100_001] {
        assert_eq!(
            app.as_owner("PATCH", &url, Some(json!({ "send_rate_per_second": bad })))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let r = app
        .as_owner("PATCH", &url, Some(json!({ "send_rate_per_second": 50 })))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let rate: Option<i32> =
        sqlx::query_scalar("SELECT send_rate_per_second FROM clients WHERE id = $1::uuid")
            .bind(&company.id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(rate, Some(50));
    // Account managers can't (they lack UpdateClients for unassigned companies).
    let (_, manager) = app.create_staff("account_manager").await;
    assert_ne!(
        app.admin(
            "PATCH",
            &url,
            Some(&manager),
            Some(json!({ "send_rate_per_second": 10 }))
        )
        .await
        .status,
        StatusCode::OK
    );
}

// ===========================================================================
// 21. Worker review: rate limits, "slow down", unknown results, lease heartbeat
// ===========================================================================

/// An app whose SMS provider always fails with `kind`.
async fn app_with_failing_sms(pool: PgPool, kind: FailureKind, policy: &str) -> TestApp {
    let mut config = Config::test_defaults();
    config.lease_expiry_policy = policy.into();
    TestApp::with(
        pool,
        config,
        SmsProvider::Failing { kind },
        EmailProvider::Console,
    )
    .await
}

#[sqlx::test]
async fn throttled_sends_retry_without_using_attempts(pool: PgPool) {
    let throttled = FailureKind::Throttled {
        retry_after_seconds: Some(0.0),
    };
    let app = app_with_failing_sms(pool, throttled, "resend").await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001"], "hi").await;

    // Ten "slow down" replies in a row: still queued, still 0 attempts used.
    for _ in 0..10 {
        sqlx::query("UPDATE messages SET next_attempt_at = now()")
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 1);
    }
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'queued' AND attempts = 0")
            .await,
        1,
        "being told to slow down is not the message's fault"
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        9,
        "not refunded: it will still be sent"
    );
}

#[sqlx::test]
async fn uncertain_sends_follow_the_lease_policy(pool: PgPool) {
    // mark_unknown: never resend a message that may have gone out.
    let app = app_with_failing_sms(pool, FailureKind::Uncertain, "mark_unknown").await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let r = app.send_sms(&company.key, &["+447700900001"], "hi").await;
    let batch_id = r.body["batch_id"].as_str().unwrap().to_string();

    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'unknown'")
            .await,
        1
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        9,
        "may have been delivered: no refund"
    );
    let r = app
        .public(
            "GET",
            &format!("/v1/batches/{batch_id}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(
        (r.body["unknown"].clone(), r.body["finished"].clone()),
        (json!(1), json!(true))
    );
}

#[sqlx::test]
async fn uncertain_sends_are_retried_under_resend_then_marked_unknown(pool: PgPool) {
    let app = app_with_failing_sms(pool, FailureKind::Uncertain, "resend").await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001"], "hi").await;

    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'queued' AND attempts = 1")
            .await,
        1,
        "resend policy: try again"
    );
    // On the last attempt an unknown result is recorded as unknown, not refunded as failed.
    sqlx::query("UPDATE messages SET attempts = $1, next_attempt_at = now()")
        .bind(worker::MAX_ATTEMPTS - 1)
        .execute(&app.state.db)
        .await
        .unwrap();
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'unknown'")
            .await,
        1
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
}

#[sqlx::test]
async fn lease_heartbeat_renews_only_its_own_messages(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;

    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();
    sqlx::query(
        "UPDATE messages SET status = 'sending', next_attempt_at = now() + interval '10 seconds',
                lease_token = CASE WHEN recipient = '+447700900001' THEN $1 ELSE $2 END",
    )
    .bind(mine)
    .bind(theirs)
    .execute(&app.state.db)
    .await
    .unwrap();

    assert_eq!(
        worker::renew_lease(&app.state, Channel::Sms, mine)
            .await
            .unwrap(),
        1
    );
    let renewed: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM next_attempt_at - now())::float8 FROM messages WHERE lease_token = $1",
    )
    .bind(mine)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert!(renewed > 250.0, "pushed out to about 5 minutes: {renewed}");
    let untouched: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM next_attempt_at - now())::float8 FROM messages WHERE lease_token = $1",
    )
    .bind(theirs)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert!(untouched < 15.0, "another worker's lease is left alone");
}

#[sqlx::test]
async fn provider_rate_limit_spaces_out_sends(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.sms_rate_per_second = 20.0; // one every 50 ms
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let recipients: Vec<String> = (0..10).map(|i| format!("+4477009{i:05}")).collect();
    let to: Vec<&str> = recipients.iter().map(String::as_str).collect();
    app.send_sms(&company.key, &to, "hi").await;

    let started = std::time::Instant::now();
    assert_eq!(
        worker::run_once(&app.state, Channel::Sms).await.unwrap(),
        10
    );
    let took = started.elapsed();
    // 10 sends at 20/s: the last starts ~450 ms after the first.
    assert!(
        took >= std::time::Duration::from_millis(400),
        "took {took:?}"
    );
}

// ===========================================================================
// 22. Growth features: stats, actions, contacts, templates, personalised
//     and scheduled sends, delivery reports, suppressions, webhooks
// ===========================================================================

/// A raw request with any content type (delivery reports aren't JSON).
fn raw_request(uri: &str, content_type: &str, body: String) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap()
}

const DELIVERY_SECRET: &str = "test-delivery-secret-0123456789abcdef";
const SES_TOPIC: &str = "arn:aws:sns:eu-west-1:123456789012:ses-events";

/// An SNS envelope carrying one SES event.
fn sns_notification(event: Value) -> String {
    json!({
        "Type": "Notification",
        "MessageId": Uuid::new_v4().to_string(),
        "TopicArn": SES_TOPIC,
        "Message": event.to_string(),
    })
    .to_string()
}

async fn provider_id_of(app: &TestApp, recipient: &str) -> String {
    sqlx::query_scalar("SELECT provider_message_id FROM messages WHERE recipient = $1")
        .bind(recipient)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

#[sqlx::test]
async fn stats_summary_daily_and_platform_overview(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    app.send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();

    let r = app
        .public("GET", "/v1/stats/summary?days=7", Some(&company.key), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let sms = &r.body["channels"]["sms"];
    assert_eq!(sms["messages"], 2);
    assert_eq!(sms["sent"], 2);
    assert_eq!(sms["credits_spent"], 2);
    assert_eq!(sms["credits_bought"], 100);
    assert_eq!(sms["balance"], 98);
    assert_eq!(sms["success_rate_percent"], 100.0);
    assert_eq!(r.body["channels"]["email"]["messages"], 0);

    let r = app
        .public(
            "GET",
            "/v1/stats/daily?channel=sms",
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["time_zone"], "Africa/Nairobi");
    assert_eq!(r.body["series"][0]["sent"], 2);

    // Days are calendar days in Nairobi: a message from one minute before
    // midnight yesterday isn't "today" (days=1), but is in days=2.
    sqlx::query(
        "UPDATE messages SET created_at =
            ((now() AT TIME ZONE 'Africa/Nairobi')::date::timestamp AT TIME ZONE 'Africa/Nairobi')
            - interval '1 minute'
         WHERE recipient = '+447700900002'",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
    let today = app
        .public("GET", "/v1/stats/summary?days=1", Some(&company.key), None)
        .await;
    assert_eq!(
        today.body["channels"]["sms"]["messages"], 1,
        "{:?}",
        today.body
    );
    let two = app
        .public("GET", "/v1/stats/daily?days=2", Some(&company.key), None)
        .await;
    assert_eq!(
        two.body["series"].as_array().unwrap().len(),
        2,
        "{:?}",
        two.body
    );
    assert_eq!(
        app.public(
            "GET",
            "/v1/stats/summary?tz=Mars/Base",
            Some(&company.owner),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    for bad in [
        "/v1/stats/daily?tz=Mars/Base",
        "/v1/stats/summary?days=0",
        "/v1/stats/summary?days=400",
    ] {
        assert_eq!(
            app.public("GET", bad, Some(&company.owner), None)
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // Another company sees only its own numbers.
    let other = app.create_company("Other").await;
    let r = app
        .public("GET", "/v1/stats/summary", Some(&other.owner), None)
        .await;
    assert_eq!(r.body["channels"]["sms"]["messages"], 0);

    // Staff overview: owners yes, account managers no.
    let r = app.as_owner("GET", "/admin/stats/overview", None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["companies"]["total"], 2);
    assert_eq!(r.body["messages"]["sms"]["sent"]["last_24h"], 2);
    assert_eq!(r.body["top_companies_7d"][0]["name"], "Acme");
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin("GET", "/admin/stats/overview", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn message_search_and_csv_export(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let r = app
        .send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    let batch_id = r.body["batch_id"].as_str().unwrap().to_string();
    worker::run_once(&app.state, Channel::Sms).await.unwrap();

    let r = app
        .public(
            "GET",
            &format!("/v1/messages?batch_id={batch_id}&status=sent"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 2);
    // People type numbers with spaces; the search normalises them.
    let r = app
        .public(
            "GET",
            "/v1/messages?recipient=%2B44%207700%20900001",
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        app.public("GET", "/v1/messages?status=weird", Some(&company.key), None)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // Paging.
    let r = app
        .public("GET", "/v1/messages?limit=1", Some(&company.key), None)
        .await;
    let next = r.body["next_before_id"].as_i64().unwrap();
    let r = app
        .public(
            "GET",
            &format!("/v1/messages?limit=1&before_id={next}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 1);

    let r = app
        .public("GET", "/v1/messages/export", Some(&company.key), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    let csv = r.body.as_str().unwrap();
    assert!(csv.starts_with("id,batch_id,channel,recipient,status"));
    assert_eq!(csv.lines().count(), 3, "header + 2 messages");
    assert!(csv.contains("+447700900001"));

    // Other companies see nothing.
    let other = app.create_company("Other").await;
    let r = app
        .public("GET", "/v1/messages", Some(&other.key), None)
        .await;
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 0);
}

#[sqlx::test]
async fn cancel_batch_refunds_messages_not_yet_sent(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.client_send_rate = 1; // spread out, so most stay queued
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let r = app
        .send_sms(
            &company.key,
            &["+447700900001", "+447700900002", "+447700900003"],
            "hi",
        )
        .await;
    let batch_id = r.body["batch_id"].as_str().unwrap().to_string();
    // Pin the 2nd and 3rd an hour out, so however slow this machine is,
    // only the first is due.
    sqlx::query(
        "UPDATE messages SET next_attempt_at = now() + interval '1 hour'
         WHERE batch_id = $1::uuid AND recipient <> '+447700900001'",
    )
    .bind(&batch_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    worker::run_once(&app.state, Channel::Sms).await.unwrap(); // sends the first one
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 7);

    // A viewer can read batches but not cancel them.
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let url = format!("/v1/batches/{batch_id}/cancel");
    assert_eq!(
        app.public("POST", &url, Some(&viewer), None).await.status,
        StatusCode::FORBIDDEN
    );

    let r = app.public("POST", &url, Some(&company.key), None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        (
            r.body["cancelled"].clone(),
            r.body["credits_refunded"].clone()
        ),
        (json!(2), json!(2))
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
    let r = app.public("POST", &url, Some(&company.key), None).await;
    assert_eq!(r.body["cancelled"], 0, "nothing left to cancel");

    let r = app
        .public(
            "GET",
            &format!("/v1/batches/{batch_id}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(
        (
            r.body["sent"].clone(),
            r.body["cancelled"].clone(),
            r.body["finished"].clone()
        ),
        (json!(1), json!(2), json!(true))
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM audit_log WHERE action = 'batch.cancelled'")
            .await,
        2
    );

    let other = app.create_company("Other").await;
    assert_eq!(
        app.public("POST", &url, Some(&other.key), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn retry_failed_messages_charges_again(pool: PgPool) {
    let app = TestApp::with(
        pool,
        Config::test_defaults(),
        SmsProvider::Failing {
            kind: FailureKind::Permanent,
        },
        EmailProvider::Console,
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 3).await;
    let r = app
        .send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    let batch_id = r.body["batch_id"].as_str().unwrap().to_string();
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        3,
        "failures were refunded"
    );

    let url = format!("/v1/batches/{batch_id}/retry-failed");
    let r = app.public("POST", &url, Some(&company.key), None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["requeued"], 2);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'queued' AND attempts = 0")
            .await,
        2
    );
    // Nothing failed any more.
    assert_eq!(
        app.public("POST", &url, Some(&company.key), None)
            .await
            .status,
        StatusCode::CONFLICT
    );

    // They fail again; now there aren't enough credits to retry both.
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    sqlx::query(&format!(
        "UPDATE clients SET sms_credits = 1 WHERE id = '{}'",
        company.id
    ))
    .execute(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        app.public("POST", &url, Some(&company.key), None)
            .await
            .status,
        StatusCode::PAYMENT_REQUIRED
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'failed'")
            .await,
        2,
        "nothing changed"
    );
}

#[sqlx::test]
async fn contacts_crud_import_and_isolation(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let token = &company.owner;

    let r = app
        .public(
            "POST",
            "/v1/contacts",
            Some(token),
            Some(json!({
                "name": "Wanjiku Kamau", "phone": "0612 345 678", "attributes": { "balance": 1200 }
            })),
        )
        .await;
    // Local numbers without a country code are refused unless they're Kenyan
    // mobiles (0712..., which become +254712...).
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.body);
    let r = app
        .public("POST", "/v1/contacts", Some(token), Some(json!({
            "name": "Wanjiku Kamau", "phone": "+254 712 345 678", "attributes": { "balance": 1200 }
        })))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["phone"], "+254712345678");
    let id = r.body["id"].as_str().unwrap().to_string();
    let r = app
        .public(
            "POST",
            "/v1/contacts",
            Some(token),
            Some(json!({ "phone": "+254712345678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    for bad in [
        json!({ "name": "No address" }),
        json!({ "phone": "123" }),
        json!({ "email": "nope" }),
        json!({ "phone": "+254712000000", "attributes": { "bad key": "x" } }),
        json!({ "phone": "+254712000000", "attributes": { "nested": { "a": 1 } } }),
    ] {
        assert_eq!(
            app.public("POST", "/v1/contacts", Some(token), Some(bad.clone()))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    // Import: one update (same phone), two new, one bad row, one in-file duplicate.
    let r = app
        .public(
            "POST",
            "/v1/contacts/import",
            Some(token),
            Some(json!({ "contacts": [
                { "phone": "+254712345678", "attributes": { "school": "Moi" } },
                { "name": "Otieno", "phone": "+254722000001" },
                { "name": "Otieno Again", "phone": "+254722000001" },
                { "name": "Mail Only", "email": "Mail@Example.com" },
                { "name": "Broken", "phone": "abc" }
            ]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        (
            r.body["created"].clone(),
            r.body["updated"].clone(),
            r.body["invalid"].clone()
        ),
        (json!(2), json!(1), json!(1))
    );
    assert_eq!(r.body["invalid_rows"][0]["row"], 5);

    let r = app
        .public("GET", &format!("/v1/contacts/{id}"), Some(token), None)
        .await;
    assert_eq!(
        r.body["name"], "Wanjiku Kamau",
        "a blank name in the import doesn't erase it"
    );
    assert_eq!(
        r.body["attributes"],
        json!({ "balance": 1200, "school": "Moi" })
    );

    let r = app
        .public("GET", "/v1/contacts?search=otieno", Some(token), None)
        .await;
    assert_eq!(r.body["total"], 1);
    assert_eq!(
        r.body["contacts"][0]["name"], "Otieno Again",
        "the later duplicate wins"
    );
    let r = app
        .public("GET", "/v1/contacts?search=%25", Some(token), None)
        .await;
    assert_eq!(
        r.body["total"], 0,
        "% is matched literally, not as a wildcard"
    );

    let r = app
        .public(
            "PATCH",
            &format!("/v1/contacts/{id}"),
            Some(token),
            Some(json!({ "opted_out": true })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["opted_out"], true);
    let r = app
        .public("GET", "/v1/contacts?opted_out=true", Some(token), None)
        .await;
    assert_eq!(r.body["total"], 1);

    // Another company can't see or change it.
    let other = app.create_company("Other").await;
    for (method, body) in [
        ("GET", None),
        ("PATCH", Some(json!({ "name": "x" }))),
        ("DELETE", None),
    ] {
        assert_eq!(
            app.public(
                method,
                &format!("/v1/contacts/{id}"),
                Some(&other.owner),
                body
            )
            .await
            .status,
            StatusCode::NOT_FOUND
        );
    }
    // Billing staff don't manage contacts.
    let (_, billing) = app.add_member(&company, "billing").await;
    assert_eq!(
        app.public("GET", "/v1/contacts", Some(&billing), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    assert_eq!(
        app.public("DELETE", &format!("/v1/contacts/{id}"), Some(token), None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.public("GET", &format!("/v1/contacts/{id}"), Some(token), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn groups_and_members(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    let token = &company.key; // keys may manage contacts

    let group = app
        .public(
            "POST",
            "/v1/groups",
            Some(token),
            Some(json!({ "name": "Parents" })),
        )
        .await;
    assert_eq!(group.status, StatusCode::CREATED, "{:?}", group.body);
    let group_id = group.body["id"].as_str().unwrap().to_string();
    assert_eq!(
        app.public(
            "POST",
            "/v1/groups",
            Some(token),
            Some(json!({ "name": "parents" }))
        )
        .await
        .status,
        StatusCode::CONFLICT,
        "names are unique ignoring case"
    );

    let mine = app
        .public(
            "POST",
            "/v1/contacts",
            Some(token),
            Some(json!({ "phone": "+254712345678" })),
        )
        .await;
    let theirs = app
        .public(
            "POST",
            "/v1/contacts",
            Some(&other.key),
            Some(json!({ "phone": "+254799999999" })),
        )
        .await;
    let members = format!("/v1/groups/{group_id}/members");
    let r = app
        .public(
            "POST",
            &members,
            Some(token),
            Some(json!({ "contact_ids": [mine.body["id"], theirs.body["id"]] })),
        )
        .await;
    assert_eq!(
        r.body["added"], 1,
        "another company's contact can't be added"
    );

    let r = app.public("GET", "/v1/groups", Some(token), None).await;
    assert_eq!(r.body[0]["members"], 1);
    let r = app
        .public(
            "GET",
            &format!("/v1/contacts?group_id={group_id}"),
            Some(token),
            None,
        )
        .await;
    assert_eq!(r.body["total"], 1);

    let r = app
        .public(
            "DELETE",
            &members,
            Some(token),
            Some(json!({ "contact_ids": [mine.body["id"]] })),
        )
        .await;
    assert_eq!(r.body["removed"], 1);
    assert_eq!(
        app.public(
            "POST",
            &members,
            Some(&other.key),
            Some(json!({ "contact_ids": [theirs.body["id"]] }))
        )
        .await
        .status,
        StatusCode::NOT_FOUND,
        "another company's group"
    );
    assert_eq!(
        app.public(
            "DELETE",
            &format!("/v1/groups/{group_id}"),
            Some(token),
            None
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM contacts").await,
        2,
        "deleting a group keeps its contacts"
    );
}

#[sqlx::test]
async fn templates_crud_and_preview(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let token = &company.owner;

    for bad in [
        json!({ "name": "x", "channel": "sms", "body": "Hi {{first name}}" }),
        json!({ "name": "x", "channel": "sms", "body": "Hi {{name" }),
        json!({ "name": "x", "channel": "sms", "body": "Hi", "subject": "SMS has none" }),
        json!({ "name": "x", "channel": "email", "body": "Hi" }),
        json!({ "name": "", "channel": "sms", "body": "Hi" }),
    ] {
        assert_eq!(
            app.public("POST", "/v1/templates", Some(token), Some(bad.clone()))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let r = app
        .public(
            "POST",
            "/v1/templates",
            Some(token),
            Some(json!({
                "name": "Fee reminder", "channel": "sms",
                "body": "Hi {{first_name|Parent}}, fees balance is KES {{balance|0}}."
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(
        app.public(
            "POST",
            "/v1/templates",
            Some(token),
            Some(json!({ "name": "fee REMINDER", "channel": "sms", "body": "x" }))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );

    let contact = app
        .public("POST", "/v1/contacts", Some(token), Some(json!({
            "name": "Wanjiku Kamau", "phone": "+254712345678", "attributes": { "balance": "4,500" }
        })))
        .await;
    let preview = format!("/v1/templates/{id}/preview");
    let r = app
        .public(
            "POST",
            &preview,
            Some(token),
            Some(json!({ "contact_id": contact.body["id"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["body"], "Hi Wanjiku, fees balance is KES 4,500.");
    assert_eq!(r.body["credits_per_message"], 1);
    let r = app
        .public("POST", &preview, Some(token), Some(json!({})))
        .await;
    assert_eq!(r.body["body"], "Hi Parent, fees balance is KES 0.");

    let r = app
        .public(
            "PATCH",
            &format!("/v1/templates/{id}"),
            Some(token),
            Some(json!({ "body": "Hello {{name}}" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["body"], "Hello {{name}}");
    let r = app
        .public("GET", "/v1/templates?channel=email", Some(token), None)
        .await;
    assert_eq!(r.body.as_array().unwrap().len(), 0);

    let other = app.create_company("Other").await;
    assert_eq!(
        app.public(
            "GET",
            &format!("/v1/templates/{id}"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.public("DELETE", &format!("/v1/templates/{id}"), Some(token), None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test]
async fn personalised_send_to_a_group(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let token = &company.owner;

    let group = app
        .public(
            "POST",
            "/v1/groups",
            Some(token),
            Some(json!({ "name": "Parents" })),
        )
        .await;
    let group_id = group.body["id"].as_str().unwrap().to_string();
    let r = app
        .public("POST", "/v1/contacts/import", Some(token), Some(json!({ "group_id": group_id, "contacts": [
            { "name": "Wanjiku Kamau", "phone": "+254712000001", "attributes": { "balance": "4,500" } },
            { "name": "Otieno", "phone": "+254712000002" },
            { "name": "Opted Out", "phone": "+254712000003" },
            { "name": "Bounced", "phone": "+254712000004" },
            { "email": "no-phone@example.com" }
        ]})))
        .await;
    assert_eq!(r.body["created"], 5, "{:?}", r.body);
    sqlx::query("UPDATE contacts SET opted_out = TRUE WHERE phone = '+254712000003'")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO suppressions (channel, recipient, reason) VALUES ('sms', '+254712000004', 'manual')")
        .execute(&app.state.db).await.unwrap();

    let r = app
        .public("POST", "/v1/send", Some(token), Some(json!({
            "channel": "sms",
            "group_ids": [group_id],
            "to": ["+254799000000"],
            "message": "Hi {{first_name|Parent}}, balance {{balance|0}}. {{school|Our school}} thanks you.",
            "variables": { "school": "Moi Girls" }
        })))
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    // Typed number + Wanjiku + Otieno; opted-out left out of the group,
    // the suppressed number skipped (not charged), no-phone contact ignored.
    assert_eq!(r.body["messages"], 3, "{:?}", r.body);
    assert_eq!(r.body["skipped"], 1);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 97);

    let body_for = |phone: &'static str| {
        let db = app.state.db.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT COALESCE(m.body_override, b.body) FROM messages m JOIN batches b ON b.id = m.batch_id
                 WHERE m.recipient = $1",
            )
            .bind(phone)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        body_for("+254712000001").await,
        "Hi Wanjiku, balance 4,500. Moi Girls thanks you."
    );
    assert_eq!(
        body_for("+254712000002").await,
        "Hi Otieno, balance 0. Moi Girls thanks you."
    );
    assert_eq!(
        body_for("+254799000000").await,
        "Hi Parent, balance 0. Moi Girls thanks you."
    );

    // The portal's message page: flagged personalised, each person's text listed.
    let batch_url = format!("/v1/batches/{}", r.body["batch_id"].as_str().unwrap());
    let status = app.public("GET", &batch_url, Some(token), None).await;
    assert_eq!(status.body["personalised"], true, "{:?}", status.body);
    let list = app
        .public(
            "GET",
            &format!(
                "/v1/messages?batch_id={}",
                r.body["batch_id"].as_str().unwrap()
            ),
            Some(token),
            None,
        )
        .await;
    assert_eq!(list.status, StatusCode::OK, "{:?}", list.body);
    let texts: Vec<(String, String)> = list.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["recipient"].as_str().unwrap().to_string(),
                m["text"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(
        texts.contains(&(
            "+254712000001".into(),
            "Hi Wanjiku, balance 4,500. Moi Girls thanks you.".into()
        )),
        "{texts:?}"
    );
    assert!(
        texts.contains(&(
            "+254799000000".into(),
            "Hi Parent, balance 0. Moi Girls thanks you.".into()
        )),
        "{texts:?}"
    );

    // The worker sends the personalised text.
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 3);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent'")
            .await,
        3
    );
}

#[sqlx::test]
async fn send_endpoint_validation_and_permissions(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let token = &company.owner;
    let email_template = app
        .public(
            "POST",
            "/v1/templates",
            Some(token),
            Some(json!({
                "name": "Welcome", "channel": "email", "subject": "Hi {{name}}", "body": "Welcome!"
            })),
        )
        .await;

    let cases = [
        (
            json!({ "channel": "sms", "to": ["+254712000001"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "x", "template_id": email_template.body["id"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "template_id": email_template.body["id"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "message": "x" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "group_ids": [Uuid::new_v4()], "message": "x" }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "x", "repeat": "hourly" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "x", "send_at": "tomorrow" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "x", "send_at": "2020-01-01T00:00:00Z" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "x", "variables": { "bad key": "v" } }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "channel": "sms", "to": ["+254712000001"], "message": "{{name}}" }),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (body, expected) in cases {
        let r = app
            .public("POST", "/v1/send", Some(token), Some(body.clone()))
            .await;
        assert_eq!(r.status, expected, "{body} -> {:?}", r.body);
    }
    // Billing can't send.
    let (_, billing) = app.add_member(&company, "billing").await;
    let ok = json!({ "channel": "sms", "to": ["+254712000001"], "message": "hello" });
    assert_eq!(
        app.public("POST", "/v1/send", Some(&billing), Some(ok.clone()))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Idempotency works on /v1/send too.
    let send_with_key = |body: Value| {
        let request = build(
            "POST",
            "/v1/send",
            Some(token),
            Some(&body),
            &[("idempotency-key", "same-1")],
        );
        send(&app.public, request)
    };
    assert_eq!(send_with_key(ok.clone()).await.status, StatusCode::ACCEPTED);
    assert_eq!(send_with_key(ok).await.body["status"], "already_accepted");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
}

#[sqlx::test]
async fn scheduled_sends_run_repeat_and_can_be_managed(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let in_an_hour = sms_email_platform::timestamp::Timestamp(
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    )
    .to_rfc3339();

    let r = app
        .public(
            "POST",
            "/v1/send",
            Some(&company.key),
            Some(json!({
                "channel": "sms", "to": ["+254712000001"], "message": "Weekly hello",
                "send_at": in_an_hour, "repeat": "weekly", "name": "Monday hello"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["estimated_credits_per_run"], 1);
    let id = r.body["schedule_id"].as_str().unwrap().to_string();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        10,
        "nothing charged yet"
    );
    assert_eq!(
        sms_email_platform::scheduler::run_due(&app.state)
            .await
            .unwrap(),
        0,
        "not due"
    );

    // Make it due and run it.
    sqlx::query("UPDATE scheduled_sends SET next_run_at = now() - interval '1 second'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        sms_email_platform::scheduler::run_due(&app.state)
            .await
            .unwrap(),
        1
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
    let r = app
        .public(
            "GET",
            &format!("/v1/schedules/{id}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        (r.body["status"].clone(), r.body["run_count"].clone()),
        (json!("active"), json!(1))
    );
    assert!(r.body["last_batch_id"].is_string());
    assert_eq!(r.body["spec"]["message"], "Weekly hello");
    assert_eq!(
        sms_email_platform::scheduler::run_due(&app.state)
            .await
            .unwrap(),
        0,
        "next run is next week"
    );

    // Crash safety: replaying the same run number never sends twice.
    sqlx::query(
        "UPDATE scheduled_sends SET run_count = 0, next_run_at = now() - interval '1 second'",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
    sms_email_platform::scheduler::run_due(&app.state)
        .await
        .unwrap();
    assert_eq!(app.count("SELECT COUNT(*) FROM batches").await, 1);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);

    // Pause, resume, cancel.
    let pause = format!("/v1/schedules/{id}/pause");
    let resume = format!("/v1/schedules/{id}/resume");
    let one = format!("/v1/schedules/{id}");
    let act = |path: &str, method: &'static str| {
        let path = path.to_string();
        let key = company.key.clone();
        let app = &app;
        async move { app.public(method, &path, Some(&key), None).await }
    };
    assert_eq!(act(&pause, "POST").await.status, StatusCode::OK);
    assert_eq!(act(&pause, "POST").await.status, StatusCode::CONFLICT);
    assert_eq!(act(&resume, "POST").await.status, StatusCode::OK);
    assert_eq!(act(&one, "DELETE").await.status, StatusCode::OK);
    assert_eq!(act(&one, "DELETE").await.status, StatusCode::CONFLICT);
    let r = app
        .public("GET", "/v1/schedules", Some(&company.key), None)
        .await;
    assert_eq!(r.body[0]["status"], "cancelled");

    let other = app.create_company("Other").await;
    assert_eq!(
        app.public(
            "GET",
            &format!("/v1/schedules/{id}"),
            Some(&other.key),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn schedules_skip_without_credits_and_pause_when_access_is_lost(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    // No credits at all.
    let r = app
        .public(
            "POST",
            "/v1/send",
            Some(&company.key),
            Some(json!({
                "channel": "sms", "to": ["+254712000001"], "message": "Daily", "repeat": "daily"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(
        sms_email_platform::scheduler::run_due(&app.state)
            .await
            .unwrap(),
        1
    );
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, last_error FROM scheduled_sends")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(status, "active", "recurring schedules carry on");
    assert!(error.unwrap().contains("not enough credits"));
    assert_eq!(
        app.count("SELECT COUNT(*) FROM notifications WHERE kind = 'schedule_problem'")
            .await,
        1
    );

    // The key that created it is revoked: the next run pauses instead.
    let key_id: Uuid = sqlx::query_scalar("SELECT created_by_key FROM scheduled_sends")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let r = app
        .public(
            "DELETE",
            &format!("/v1/api-keys/{key_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert!(r.status.is_success(), "{:?}", r.body);
    sqlx::query("UPDATE scheduled_sends SET next_run_at = now() - interval '1 second'")
        .execute(&app.state.db)
        .await
        .unwrap();
    sms_email_platform::scheduler::run_due(&app.state)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM scheduled_sends")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(status, "paused");
}

#[sqlx::test]
async fn africastalking_delivery_reports(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+447700900001", "+447700900002"], "hi")
        .await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    let first = provider_id_of(&app, "+447700900001").await;
    let second = provider_id_of(&app, "+447700900002").await;
    let report = |secret: &str, form: String| {
        send(
            &app.public,
            raw_request(
                &format!("/webhooks/africastalking/{secret}"),
                "application/x-www-form-urlencoded",
                form,
            ),
        )
    };

    assert_eq!(
        report("wrong", format!("id={first}&status=Success"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r = report(
        DELIVERY_SECRET,
        format!("id={first}&status=Success&phoneNumber=%2B447700900001"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["recorded"], true);
    // Intermediate steps change nothing; a late "Failed" can't undo "delivered".
    report(DELIVERY_SECRET, format!("id={first}&status=Buffered")).await;
    report(
        DELIVERY_SECRET,
        format!("id={first}&status=Failed&failureReason=AbsentSubscriber"),
    )
    .await;
    let r = report(
        DELIVERY_SECRET,
        format!("id={second}&status=Failed&failureReason=AbsentSubscriber"),
    )
    .await;
    assert_eq!(r.body["recorded"], true);

    let (status, detail): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT delivery_status, delivery_detail FROM messages WHERE provider_message_id = $1",
    )
    .bind(&first)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!((status.as_deref(), detail), (Some("delivered"), None));
    let r = app
        .public("GET", "/v1/stats/summary", Some(&company.key), None)
        .await;
    assert_eq!(r.body["channels"]["sms"]["delivered"], 1);
    assert_eq!(r.body["channels"]["sms"]["undelivered"], 1);
    assert_eq!(r.body["channels"]["sms"]["delivery_rate_percent"], 50.0);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        8,
        "undelivered SMS are not refunded"
    );
}

#[sqlx::test]
async fn ses_bounces_and_complaints_feed_the_suppression_list(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "email", 10).await;
    let email = json!({ "to": ["gone@example.com", "angry@example.com", "happy@example.com"], "subject": "Hi", "body": "Hello" });
    app.public("POST", "/v1/email", Some(&company.key), Some(email))
        .await;
    worker::run_once(&app.state, Channel::Email).await.unwrap();
    let gone = provider_id_of(&app, "gone@example.com").await;
    let angry = provider_id_of(&app, "angry@example.com").await;
    let happy = provider_id_of(&app, "happy@example.com").await;
    let ses = |body: String| {
        send(
            &app.public,
            raw_request(
                &format!("/webhooks/ses/{DELIVERY_SECRET}"),
                "text/plain; charset=UTF-8",
                body,
            ),
        )
    };

    let r = ses(sns_notification(json!({
        "eventType": "Bounce", "mail": { "messageId": gone },
        "bounce": { "bounceType": "Permanent", "bounceSubType": "General",
                    "bouncedRecipients": [{ "emailAddress": "Gone@Example.com" }] }
    })))
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    ses(sns_notification(json!({
        "notificationType": "Complaint", "mail": { "messageId": angry },
        "complaint": { "complainedRecipients": [{ "emailAddress": "angry@example.com" }] }
    })))
    .await;
    ses(sns_notification(
        json!({ "eventType": "Delivery", "mail": { "messageId": happy } }),
    ))
    .await;

    let statuses: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT recipient, delivery_status FROM messages ORDER BY recipient")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        statuses,
        vec![
            ("angry@example.com".into(), Some("complained".into())),
            ("gone@example.com".into(), Some("bounced".into())),
            ("happy@example.com".into(), Some("delivered".into())),
        ]
    );

    // Wrong SNS topic: refused.
    let forged = json!({ "Type": "Notification", "TopicArn": "arn:aws:sns:eu-west-1:999:evil",
                         "Message": json!({ "eventType": "Delivery", "mail": { "messageId": gone } }).to_string() });
    assert_eq!(ses(forged.to_string()).await.status, StatusCode::FORBIDDEN);

    // Future sends skip suppressed addresses (for EVERY company) at no charge.
    let other = app.create_company("Other").await;
    app.top_up(&other.id, "email", 10).await;
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&other.key),
            Some(json!({
                "to": ["gone@example.com", "new@example.com"], "subject": "Hi", "body": "Hello"
            })),
        )
        .await;
    assert_eq!(
        (r.body["messages"].clone(), r.body["skipped"].clone()),
        (json!(1), json!(1))
    );
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&other.key),
            Some(json!({ "to": ["angry@example.com"], "subject": "Hi", "body": "Hello" })),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "only suppressed recipients"
    );
    assert_eq!(app.balance(&other.id, Channel::Email).await, 9);

    // Staff can see and lift a suppression.
    let r = app
        .as_owner(
            "GET",
            "/admin/suppressions?recipient=gone@example.com",
            None,
        )
        .await;
    assert_eq!(r.body[0]["reason"], "bounce");
    assert_eq!(
        app.as_owner("DELETE", "/admin/suppressions/email/gone@example.com", None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(app.count("SELECT COUNT(*) FROM suppressions").await, 1);
}

/// A tiny webhook receiver on 127.0.0.1 that records what it gets.
type Received = std::sync::Arc<std::sync::Mutex<Vec<(HeaderMap, String)>>>;

async fn start_receiver() -> (String, Received) {
    use axum::extract::State;
    let received: Received = Default::default();
    async fn ok(State(r): State<Received>, headers: HeaderMap, body: String) -> StatusCode {
        r.lock().unwrap().push((headers, body));
        StatusCode::OK
    }
    async fn broken() -> StatusCode {
        StatusCode::INTERNAL_SERVER_ERROR
    }
    let router = Router::new()
        .route("/hook", axum::routing::post(ok))
        .route("/broken", axum::routing::post(broken))
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, received)
}

#[sqlx::test]
async fn webhooks_are_signed_delivered_and_retried(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let (base, received) = start_receiver().await;

    // People only: API keys can never manage webhooks.
    let body =
        json!({ "url": format!("{base}/hook"), "events": ["message.sent", "message.delivered"] });
    assert_eq!(
        app.public(
            "POST",
            "/v1/webhooks",
            Some(&company.key),
            Some(body.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public(
            "POST",
            "/v1/webhooks",
            Some(&company.owner),
            Some(json!({ "url": format!("{base}/hook"), "events": ["message.everything"] }))
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    let r = app
        .public("POST", "/v1/webhooks", Some(&company.owner), Some(body))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let secret = r.body["secret"].as_str().unwrap().to_string();
    let endpoint_id = r.body["id"].as_str().unwrap().to_string();
    assert!(secret.starts_with("whsec_"));
    let stored: String = sqlx::query_scalar("SELECT secret_encrypted FROM webhook_endpoints")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert!(!stored.contains(&secret), "the secret is stored encrypted");
    let r = app
        .public("GET", "/v1/webhooks", Some(&company.owner), None)
        .await;
    assert!(
        r.body[0].get("secret").is_none(),
        "listing never shows the secret"
    );

    // A send produces a signed "message.sent" delivery.
    app.send_sms(&company.key, &["+447700900001"], "hi").await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        sms_email_platform::webhooks::deliver_due(&app.state)
            .await
            .unwrap(),
        1
    );
    let (headers, payload) = received.lock().unwrap()[0].clone();
    assert_eq!(headers["stemic-event"], "message.sent");
    let signature = headers["stemic-signature"].to_str().unwrap().to_string();
    let timestamp: i64 = signature
        .split(',')
        .next()
        .unwrap()
        .trim_start_matches("t=")
        .parse()
        .unwrap();
    assert_eq!(
        signature,
        sms_email_platform::webhooks::signature(&secret, timestamp, &payload)
    );
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["event"], "message.sent");
    assert_eq!(payload["data"]["recipient"], "+447700900001");

    // Test event, and the delivery log.
    let r = app
        .public(
            "POST",
            &format!("/v1/webhooks/{endpoint_id}/test"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    sms_email_platform::webhooks::deliver_due(&app.state)
        .await
        .unwrap();
    assert_eq!(received.lock().unwrap().len(), 2);
    let r = app
        .public(
            "GET",
            &format!("/v1/webhooks/{endpoint_id}/deliveries"),
            Some(&company.owner),
            None,
        )
        .await;
    assert!(r
        .body
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["status"] == "delivered"));

    // A failing server: the delivery stays pending for a later retry.
    let r = app
        .public(
            "POST",
            "/v1/webhooks",
            Some(&company.owner),
            Some(json!({ "url": format!("{base}/broken") })),
        )
        .await;
    let broken_id = r.body["id"].as_str().unwrap().to_string();
    app.public(
        "POST",
        &format!("/v1/webhooks/{broken_id}/test"),
        Some(&company.owner),
        None,
    )
    .await;
    sms_email_platform::webhooks::deliver_due(&app.state)
        .await
        .unwrap();
    let (status, attempts, code): (String, i32, Option<i32>) = sqlx::query_as(
        "SELECT status, attempts, last_status_code FROM webhook_deliveries WHERE endpoint_id = $1::uuid",
    )
    .bind(&broken_id).fetch_one(&app.state.db).await.unwrap();
    assert_eq!((status.as_str(), attempts, code), ("pending", 1, Some(500)));

    // Another company can't see these endpoints.
    let other = app.create_company("Other").await;
    assert_eq!(
        app.public(
            "GET",
            &format!("/v1/webhooks/{endpoint_id}/deliveries"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn webhook_urls_must_be_public_in_normal_mode(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.webhook_allow_private_urls = false;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let company = app.create_company("Acme").await;
    for url in [
        "http://127.0.0.1:9000/hook",
        "https://127.0.0.1/hook",
        "https://169.254.169.254/latest",
        "https://localhost/x",
        "https://10.0.0.5/x",
        "ftp://example.com/",
    ] {
        let r = app
            .public(
                "POST",
                "/v1/webhooks",
                Some(&company.owner),
                Some(json!({ "url": url })),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{url} must be refused");
    }
    let r = app
        .public(
            "POST",
            "/v1/webhooks",
            Some(&company.owner),
            Some(json!({ "url": "https://hooks.example.com/stemic" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
}

// ===========================================================================
// 23. Provider accounts set up by staff, routing and failover
// ===========================================================================

/// Owner adds a provider account; returns its id.
async fn add_provider(app: &TestApp, body: Value) -> String {
    let r = app.as_owner("POST", "/admin/providers", Some(body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    r.body["id"].as_str().unwrap().to_string()
}

#[sqlx::test]
async fn only_owners_change_providers_and_credentials_never_show(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let secret = "atsk_super_secret_value_123";
    let body = json!({
        "name": "Africa's Talking (main)", "channel": "sms", "kind": "africastalking",
        "settings": { "username": "stemic", "sender": "STEMIC" },
        "secret": { "api_key": secret }, "priority": 10
    });
    let r = app
        .as_owner("POST", "/admin/providers", Some(body.clone()))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["secret_fields"], json!(["api_key"]));
    assert_eq!(r.body["health"]["state"], "active");
    assert_eq!(r.body["sending_order"], 1);
    assert!(!r.body.to_string().contains(secret));
    let id = r.body["id"].as_str().unwrap().to_string();

    // Encrypted at rest, bound to this account.
    let stored: String =
        sqlx::query_scalar("SELECT secret_encrypted FROM provider_accounts WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(stored.starts_with("v1:") && !stored.contains(secret));

    // Not in the list, not in the audit log.
    let list = app.as_owner("GET", "/admin/providers", None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(list.body["fallback"]["sms"]["in_use"], false);
    assert_eq!(list.body["fallback"]["email"]["in_use"], true);
    assert!(!list.body.to_string().contains(secret));
    let audit = app.as_owner("GET", "/admin/audit-log", None).await;
    assert!(audit.body.to_string().contains("provider.create"));
    assert!(!audit.body.to_string().contains(secret));

    // Same name twice.
    assert_eq!(
        app.as_owner("POST", "/admin/providers", Some(body))
            .await
            .status,
        StatusCode::CONFLICT
    );

    // Sub-admins can look but not change; account managers can't look.
    let (_, sub_admin) = app.create_staff("sub_admin").await;
    assert_eq!(
        app.admin("GET", "/admin/providers", Some(&sub_admin), None)
            .await
            .status,
        StatusCode::OK
    );
    let change = json!({ "priority": 1 });
    assert_eq!(
        app.admin(
            "PATCH",
            &format!("/admin/providers/{id}"),
            Some(&sub_admin),
            Some(change)
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin("GET", "/admin/providers", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Companies never reach provider setup at all.
    let company = app.create_company("Acme").await;
    assert_eq!(
        app.public("GET", "/admin/providers", Some(&company.owner), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn provider_setup_is_checked_before_it_is_saved(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let cases = [
        (
            json!({ "name": "a", "channel": "sms", "kind": "africastalking", "secret": { "api_key": "k" } }),
            "username",
        ),
        (
            json!({ "name": "a", "channel": "sms", "kind": "africastalking", "settings": { "username": "u" } }),
            "api_key",
        ),
        (
            json!({ "name": "a", "channel": "sms", "kind": "http", "settings": { "url": "http://sms.example.com" },
                 "secret": { "api_key": "k" } }),
            "https",
        ),
        (
            json!({ "name": "a", "channel": "sms", "kind": "console", "settings": { "api_key": "oops" } }),
            "credential",
        ),
        (
            json!({ "name": "a", "channel": "sms", "kind": "ses" }),
            "can't be used for sms",
        ),
        (
            json!({ "name": "a", "channel": "fax", "kind": "console" }),
            "channel",
        ),
        (
            json!({ "name": "a", "channel": "sms", "kind": "console", "priority": 20000 }),
            "priority",
        ),
        (
            json!({ "name": "", "channel": "sms", "kind": "console" }),
            "name",
        ),
        (
            json!({ "name": "a", "channel": "email", "kind": "ses", "settings": { "region": "eu-west-1", "from": "x@y.com" },
                 "secret": { "access_key_id": "only-half" } }),
            "both",
        ),
    ];
    for (body, expected) in cases {
        let r = app
            .as_owner("POST", "/admin/providers", Some(body.clone()))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            r.body.to_string().contains(expected),
            "{body} should mention {expected}: {:?}",
            r.body
        );
    }
    assert_eq!(app.count("SELECT COUNT(*) FROM provider_accounts").await, 0);
}

#[sqlx::test]
async fn failed_sends_fall_over_to_the_backup_provider(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let broken = add_provider(
        &app,
        json!({ "name": "Broken gateway", "channel": "sms",
        "kind": "fail-temporary", "priority": 10 }),
    )
    .await;
    let backup = add_provider(
        &app,
        json!({ "name": "Backup gateway", "channel": "sms",
        "kind": "console", "priority": 20 }),
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+254712345678"], "hi").await;

    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 1);
    let (status, account): (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, provider_account_id FROM messages")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        status, "sent",
        "the backup delivered it on the first attempt"
    );
    assert_eq!(account.unwrap().to_string(), backup);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);

    let list = app.as_owner("GET", "/admin/providers", None).await;
    let accounts = list.body["accounts"].as_array().unwrap();
    let find = |id: &str| accounts.iter().find(|a| a["id"] == id).unwrap().clone();
    assert_eq!(find(&broken)["health"]["consecutive_failures"], 1);
    assert_eq!(find(&broken)["sending_order"], 1);
    assert_eq!(find(&backup)["sending_order"], 2);
}

#[sqlx::test]
async fn switching_accounts_off_takes_effect_at_once(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let rejecting = add_provider(
        &app,
        json!({ "name": "Rejects everything", "channel": "sms",
        "kind": "fail-permanent" }),
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;

    app.send_sms(&company.key, &["+254712345678"], "one").await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'failed'")
            .await,
        1
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 10, "refunded");

    // Off: with no account left, the environment fallback (console here) sends.
    let r = app
        .as_owner(
            "PATCH",
            &format!("/admin/providers/{rejecting}"),
            Some(json!({ "is_enabled": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["health"]["state"], "disabled");
    assert_eq!(r.body["sending_order"], Value::Null);

    app.send_sms(&company.key, &["+254712345679"], "two").await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    let account: Option<Uuid> =
        sqlx::query_scalar("SELECT provider_account_id FROM messages WHERE status = 'sent'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(account, None, "sent by the environment fallback");
    let list = app.as_owner("GET", "/admin/providers", None).await;
    assert_eq!(list.body["fallback"]["sms"]["in_use"], true);
}

#[sqlx::test]
async fn credentials_can_be_replaced_but_not_read(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let id = add_provider(&app, json!({ "name": "Gateway", "channel": "sms", "kind": "http",
        "settings": { "url": "https://sms.example.com/send" }, "secret": { "api_key": "first-key" } })).await;
    let before: String =
        sqlx::query_scalar("SELECT secret_encrypted FROM provider_accounts WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    let url = format!("/admin/providers/{id}");

    // Changing only the priority keeps the saved credentials.
    let r = app
        .as_owner("PATCH", &url, Some(json!({ "priority": 5 })))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["priority"], 5);
    assert_eq!(r.body["secret_fields"], json!(["api_key"]));

    // Removing the key is refused: this kind needs one.
    let r = app
        .as_owner("PATCH", &url, Some(json!({ "secret": {} })))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = app
        .as_owner(
            "PATCH",
            &url,
            Some(json!({ "secret": { "api_key": "second-key" } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let after: String =
        sqlx::query_scalar("SELECT secret_encrypted FROM provider_accounts WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_ne!(before, after);
    let audit = app.as_owner("GET", "/admin/audit-log", None).await;
    let text = audit.body.to_string();
    assert!(text.contains("credentials_replaced"));
    assert!(!text.contains("first-key") && !text.contains("second-key"));
}

#[sqlx::test]
async fn staff_can_send_a_test_message_through_one_account(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let works = add_provider(
        &app,
        json!({ "name": "Console", "channel": "sms", "kind": "console" }),
    )
    .await;
    let fails = add_provider(
        &app,
        json!({ "name": "Rejects", "channel": "sms",
        "kind": "fail-permanent", "is_enabled": false }),
    )
    .await;

    let r = app
        .as_owner(
            "POST",
            &format!("/admin/providers/{works}/test"),
            Some(json!({ "to": "+254712345678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["sent"], true);
    // Switched-off accounts can still be tested before going live.
    let r = app
        .as_owner(
            "POST",
            &format!("/admin/providers/{fails}/test"),
            Some(json!({ "to": "+254712345678" })),
        )
        .await;
    assert_eq!(r.body["sent"], false);
    assert_eq!(r.body["failure"], "Permanent");
    let r = app
        .as_owner(
            "POST",
            &format!("/admin/providers/{works}/test"),
            Some(json!({ "to": "not a number" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages").await,
        0,
        "tests aren't customer messages"
    );
    let audit = app.as_owner("GET", "/admin/audit-log", None).await;
    assert!(audit.body.to_string().contains("provider.test"));
}

#[sqlx::test]
async fn production_refuses_test_provider_kinds(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.app_env = "production".into();
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let r = app
        .as_owner(
            "POST",
            "/admin/providers",
            Some(json!({ "name": "Console", "channel": "sms", "kind": "console" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.to_string().contains("production"));
}

#[sqlx::test]
async fn database_mode_waits_for_an_account_instead_of_faking_sends(pool: PgPool) {
    let app = TestApp::with(
        pool,
        Config::test_defaults(),
        SmsProvider::NotConfigured,
        EmailProvider::Console,
    )
    .await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    app.send_sms(&company.key, &["+254712345678"], "hi").await;
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, last_error FROM messages")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(status, "queued", "kept for a retry, not failed or faked");
    assert!(error.unwrap().contains("no SMS provider is set up"));
}

// ===========================================================================
// 24. Sender IDs and pricing
// ===========================================================================

const PDF: &[u8] = b"%PDF-1.4 certificate of incorporation";

/// Uploads a document as a raw body.
async fn upload_doc(
    app: &TestApp,
    token: &str,
    sender_id: &str,
    content_type: &str,
    bytes: &[u8],
) -> Reply {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/sender-ids/{sender_id}/documents"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", content_type)
        .header("x-document-kind", "certificate_of_incorporation")
        .header("x-filename", "certificate.pdf")
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    send(&app.public, request).await
}

/// Company applies for a sender ID and submits it with one document.
async fn submitted_sender_id(app: &TestApp, company: &Company, name: &str) -> String {
    let r = app
        .public(
            "POST",
            "/v1/sender-ids",
            Some(&company.owner),
            Some(json!({
                "name": name, "purpose": "transactional", "networks": ["safaricom", "airtel"],
                "sample_message": "Your login code is 123456"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    let r = upload_doc(app, &company.owner, &id, "application/pdf", PDF).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let r = app
        .public(
            "POST",
            &format!("/v1/sender-ids/{id}/submit"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    id
}

async fn decide(app: &TestApp, id: &str, network: &str, body: Value) -> Reply {
    app.as_owner(
        "POST",
        &format!("/admin/sender-ids/{id}/networks/{network}"),
        Some(body),
    )
    .await
}

#[sqlx::test]
async fn sender_id_application_from_draft_to_sending(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;

    // Draft: no documents yet, so it can't be submitted.
    let r = app
        .public(
            "POST",
            "/v1/sender-ids",
            Some(&company.owner),
            Some(json!({
                "name": "ACMELTD", "purpose": "transactional", "networks": ["Safaricom", "airtel"],
                "sample_message": "Your login code is 123456"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["status"], "draft");
    assert_eq!(r.body["networks"].as_array().unwrap().len(), 2);
    let id = r.body["id"].as_str().unwrap().to_string();
    let submit = format!("/v1/sender-ids/{id}/submit");
    assert_eq!(
        app.public("POST", &submit, Some(&company.owner), None)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    // Files are checked by their contents, not just their declared type.
    let fake = upload_doc(
        &app,
        &company.owner,
        &id,
        "application/pdf",
        b"<html>not a pdf</html>",
    )
    .await;
    assert_eq!(fake.status, StatusCode::BAD_REQUEST);
    let wrong_type = upload_doc(&app, &company.owner, &id, "text/html", PDF).await;
    assert_eq!(wrong_type.status, StatusCode::BAD_REQUEST);
    let r = upload_doc(&app, &company.owner, &id, "application/pdf", PDF).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let doc_id = r.body["id"].as_str().unwrap().to_string();

    let r = app
        .public("POST", &submit, Some(&company.owner), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["status"], "submitted");
    // After submitting, documents are locked.
    assert_eq!(
        upload_doc(&app, &company.owner, &id, "application/pdf", PDF)
            .await
            .status,
        StatusCode::CONFLICT
    );
    // Not approved yet: can't send from it.
    let r = app
        .public(
            "POST",
            "/v1/sms",
            Some(&company.key),
            Some(json!({
            "to": ["+254712345678"], "message": "hi", "from": "ACMELTD" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Staff review it and download the document.
    let queue = app.as_owner("GET", "/admin/sender-ids", None).await;
    assert_eq!(queue.body.as_array().unwrap().len(), 1);
    let file = app
        .as_owner(
            "GET",
            &format!("/admin/sender-ids/{id}/documents/{doc_id}"),
            None,
        )
        .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.headers["content-type"], "application/pdf");
    assert!(file.headers["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("attachment"));
    assert_eq!(
        file.body,
        Value::String(String::from_utf8_lossy(PDF).into())
    );

    // Safaricom approves for a year: active, and it becomes the default.
    let r = decide(
        &app,
        &id,
        "safaricom",
        json!({ "decision": "approved",
        "reference": "SAF-123", "expires_at": "2099-01-01T00:00:00+03:00" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["status"], "active");
    assert_eq!(r.body["is_default"], true);
    // Airtel says no: still active through Safaricom.
    let r = decide(
        &app,
        &id,
        "airtel",
        json!({ "decision": "rejected", "note": "Name too generic" }),
    )
    .await;
    assert_eq!(r.body["status"], "active");
    assert_eq!(r.body["staff_note"], "Name too generic");
    let notes = app
        .public(
            "GET",
            "/v1/account/notifications",
            Some(&company.owner),
            None,
        )
        .await;
    assert!(notes.body.to_string().contains("Sender ID ACMELTD"));

    // Sends now use it by default, and `from` matches any capitalisation.
    app.send_sms(&company.key, &["+254712345678"], "default")
        .await;
    let r = app
        .public(
            "POST",
            "/v1/sms",
            Some(&company.key),
            Some(json!({
            "to": ["+254712345679"], "message": "chosen", "from": "acmeltd" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM batches WHERE sender_id = 'ACMELTD'")
            .await,
        2
    );
}

#[sqlx::test]
async fn sender_id_permissions_and_isolation(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    let id = submitted_sender_id(&app, &company, "ACMELTD").await;
    let apply = json!({ "name": "MYBRAND", "purpose": "promotional", "networks": ["safaricom"],
                        "sample_message": "Sale this weekend" });

    // Viewers and API keys can see sender IDs but not apply.
    let (_, viewer) = app.add_member(&company, "viewer").await;
    assert_eq!(
        app.public("GET", "/v1/sender-ids", Some(&viewer), None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app.public("POST", "/v1/sender-ids", Some(&viewer), Some(apply.clone()))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public(
            "POST",
            "/v1/sender-ids",
            Some(&company.key),
            Some(apply.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    // Same name twice; bad names; unknown networks.
    let again = json!({ "name": "acmeltd", "purpose": "transactional", "networks": ["safaricom"],
                        "sample_message": "x" });
    assert_eq!(
        app.public("POST", "/v1/sender-ids", Some(&company.owner), Some(again))
            .await
            .status,
        StatusCode::CONFLICT
    );
    for bad in [
        json!({ "name": "MY BRAND", "purpose": "promotional", "networks": ["safaricom"], "sample_message": "x" }),
        json!({ "name": "TOOLONGNAME12", "purpose": "promotional", "networks": ["safaricom"], "sample_message": "x" }),
        json!({ "name": "BRAND", "purpose": "spam", "networks": ["safaricom"], "sample_message": "x" }),
        json!({ "name": "BRAND", "purpose": "promotional", "networks": ["vodafone"], "sample_message": "x" }),
    ] {
        assert_eq!(
            app.public(
                "POST",
                "/v1/sender-ids",
                Some(&company.owner),
                Some(bad.clone())
            )
            .await
            .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    // Another company can't see or touch it.
    let theirs = app
        .public("GET", "/v1/sender-ids", Some(&other.owner), None)
        .await;
    assert_eq!(theirs.body.as_array().unwrap().len(), 0);
    assert_eq!(
        app.public(
            "POST",
            &format!("/v1/sender-ids/{id}/default"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.public(
            "DELETE",
            &format!("/v1/sender-ids/{id}"),
            Some(&other.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // Account managers review only their own companies.
    let (manager_id, manager) = app.create_staff("account_manager").await;
    let queue = app
        .admin("GET", "/admin/sender-ids", Some(&manager), None)
        .await;
    assert_eq!(queue.body.as_array().unwrap().len(), 0);
    let approve = json!({ "decision": "approved" });
    let url = format!("/admin/sender-ids/{id}/networks/safaricom");
    assert_eq!(
        app.admin("POST", &url, Some(&manager), Some(approve.clone()))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let assign = format!("/admin/staff/{manager_id}/clients/{}", company.id);
    assert_eq!(
        app.as_owner("PUT", &assign, None).await.status,
        StatusCode::OK
    );
    let queue = app
        .admin("GET", "/admin/sender-ids", Some(&manager), None)
        .await;
    assert_eq!(queue.body.as_array().unwrap().len(), 1);
    let r = app.admin("POST", &url, Some(&manager), Some(approve)).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["status"], "active");
}

#[sqlx::test]
async fn sender_ids_expire_with_a_reminder_first(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let id = submitted_sender_id(&app, &company, "ACMELTD").await;
    let r = decide(
        &app,
        &id,
        "safaricom",
        json!({ "decision": "approved",
        "expires_at": "2099-01-01T00:00:00+03:00" }),
    )
    .await;
    assert_eq!(r.body["status"], "active");
    let r = decide(&app, &id, "airtel", json!({ "decision": "rejected" })).await;
    assert_eq!(r.body["status"], "active");

    // 10 days left: one reminder, only once.
    sqlx::query("UPDATE sender_id_networks SET expires_at = now() + interval '10 days' WHERE network = 'safaricom'")
        .execute(&app.state.db)
        .await
        .unwrap();
    use sms_email_platform::routes::sender_ids::check_expiries;
    assert_eq!(check_expiries(&app.state).await.unwrap(), (1, 0));
    assert_eq!(check_expiries(&app.state).await.unwrap(), (0, 0));

    // Ran out: expired, no longer the default, can't be sent from.
    sqlx::query("UPDATE sender_id_networks SET expires_at = now() - interval '1 minute' WHERE network = 'safaricom'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(check_expiries(&app.state).await.unwrap(), (0, 1));
    let list = app
        .public("GET", "/v1/sender-ids", Some(&company.owner), None)
        .await;
    assert_eq!(list.body[0]["status"], "expired");
    assert_eq!(list.body[0]["is_default"], false);
    let sender: Option<String> =
        sqlx::query_scalar("SELECT sender_id FROM clients WHERE id = $1::uuid")
            .bind(&company.id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(sender, None);
    let r = app
        .public(
            "POST",
            "/v1/sms",
            Some(&company.key),
            Some(json!({
            "to": ["+254712345678"], "message": "hi", "from": "ACMELTD" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Renewal: staff record a new approval and it works again.
    let r = decide(
        &app,
        &id,
        "safaricom",
        json!({ "decision": "approved",
        "expires_at": "2099-01-01T00:00:00+03:00" }),
    )
    .await;
    assert_eq!(r.body["status"], "active");
    assert_eq!(r.body["is_default"], true);
}

#[sqlx::test]
async fn withdrawing_the_default_sender_id_clears_it(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let id = submitted_sender_id(&app, &company, "ACMELTD").await;
    decide(&app, &id, "safaricom", json!({ "decision": "approved" })).await;
    let r = app
        .public(
            "DELETE",
            &format!("/v1/sender-ids/{id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let sender: Option<String> =
        sqlx::query_scalar("SELECT sender_id FROM clients WHERE id = $1::uuid")
            .bind(&company.id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(sender, None);
    // Withdrawn names can be applied for again.
    let r = app
        .public(
            "POST",
            "/v1/sender-ids",
            Some(&company.owner),
            Some(json!({
            "name": "ACMELTD", "purpose": "transactional", "networks": ["safaricom"],
            "sample_message": "Your code is 1234" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
}

#[sqlx::test]
async fn volume_tiers_and_negotiated_prices(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let quote = async |credits: i64| {
        app.public(
            "GET",
            &format!("/v1/pricing/quote?channel=sms&credits={credits}"),
            Some(&company.owner),
            None,
        )
        .await
    };
    // No tiers yet: the default (80 cents in tests).
    let r = quote(1000).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        (r.body["basis"].clone(), r.body["amount_kes"].clone()),
        (json!("default"), json!(800))
    );
    // The top-up limits come with every quote.
    assert_eq!(r.body["min_topup_kes"], 10);
    assert!(r.body["max_topup_kes"].as_i64().unwrap() >= 10);

    // Tiers like Mobile Sasa's: the more you buy, the less per SMS.
    let tiers = json!({ "tiers": [
        { "min_credits": 1, "price_cents": 60 }, { "min_credits": 50001, "price_cents": 40 },
        { "min_credits": 500001, "price_cents": 35 } ] });
    let r = app.as_owner("PUT", "/admin/pricing/sms", Some(tiers)).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = quote(1000).await;
    assert_eq!(r.body["price_cents_per_credit"], 60);
    let r = quote(60_000).await;
    assert_eq!(
        (
            r.body["price_cents_per_credit"].clone(),
            r.body["amount_kes"].clone()
        ),
        (json!(40), json!(24_000))
    );

    // Typos are caught: a bigger tier that costs more.
    let bad = json!({ "tiers": [{ "min_credits": 1, "price_cents": 40 }, { "min_credits": 1000, "price_cents": 90 }] });
    assert_eq!(
        app.as_owner("PUT", "/admin/pricing/sms", Some(bad))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // Only owners and sub-admins set prices.
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin(
            "PUT",
            "/admin/pricing/sms",
            Some(&manager),
            Some(json!({ "tiers": [] }))
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // A negotiated price beats the tiers, and M-Pesa top-ups use it.
    let url = format!("/admin/clients/{}/prices", company.id);
    let r = app
        .as_owner("PUT", &url, Some(json!({ "sms_price_cents": 30 })))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = quote(1000).await;
    assert_eq!(
        (r.body["basis"].clone(), r.body["amount_kes"].clone()),
        (json!("negotiated"), json!(300))
    );
    let list = app
        .public("GET", "/v1/pricing", Some(&company.owner), None)
        .await;
    assert_eq!(list.body["sms"]["your_price_cents"], 30);
    assert_eq!(list.body["sms"]["tiers"].as_array().unwrap().len(), 3);
    let r = app
        .public(
            "POST",
            "/v1/topups/mpesa",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 1000, "phone": "0712345678" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["amount_kes"], 300);

    // Removing it brings the tiers back.
    app.as_owner("PUT", &url, Some(json!({ "sms_price_cents": null })))
        .await;
    assert_eq!(quote(1000).await.body["basis"], "tier");
    let audit = app.as_owner("GET", "/admin/audit-log", None).await;
    assert!(audit.body.to_string().contains("pricing.client"));
}

// ===========================================================================
// 25. Paybill and card/bank payments
// ===========================================================================

fn c2b(trans_id: &str, amount: &str, bill_ref: &str) -> Value {
    json!({ "TransactionType": "Pay Bill", "TransID": trans_id, "TransTime": "20261130103000",
            "TransAmount": amount, "BusinessShortCode": "600638", "BillRefNumber": bill_ref,
            "MSISDN": "2547*****126", "FirstName": "Jane", "LastName": "Doe" })
}

async fn account_number(app: &TestApp, company: &Company) -> String {
    let r = app
        .public("GET", "/v1/account", Some(&company.owner), None)
        .await;
    r.body["account_number"].as_str().unwrap().to_string()
}

async fn confirm_paybill(app: &TestApp, body: Value) -> Reply {
    app.public(
        "POST",
        &format!("/webhooks/mpesa-c2b/{CALLBACK_SECRET}/confirmation"),
        None,
        Some(body),
    )
    .await
}

#[sqlx::test]
async fn paybill_payments_credit_the_right_company_once(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let account = account_number(&app, &company).await;
    assert!(account.starts_with("ST"));

    // Validation: known account numbers are accepted, unknown ones refused.
    let validate = format!("/webhooks/mpesa-c2b/{CALLBACK_SECRET}/validation");
    let r = app
        .public("POST", &validate, None, Some(c2b("V1", "100", &account)))
        .await;
    assert_eq!(r.body["ResultCode"], "0");
    let r = app
        .public("POST", &validate, None, Some(c2b("V2", "100", "NOSUCH1")))
        .await;
    assert_eq!(r.body["ResultCode"], "C2B00012");

    // KES 800 at 80 cents = 1,000 SMS credits; typed in lower case with spaces.
    let r = confirm_paybill(
        &app,
        c2b(
            "RKTQDM7W6S",
            "800.00",
            &format!(" {} ", account.to_lowercase()),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["ResultCode"], 0);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    // Safaricom repeats a confirmation: credited once.
    confirm_paybill(&app, c2b("RKTQDM7W6S", "800.00", &account)).await;
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    // The "E" suffix buys email credits: KES 50 at 5 cents = 1,000.
    confirm_paybill(&app, c2b("RKTQDM7W7T", "50", &format!("{account}E"))).await;
    assert_eq!(app.balance(&company.id, Channel::Email).await, 1000);

    let r = app
        .public("GET", "/v1/topups/paybill", Some(&company.owner), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["account_numbers"]["email"], format!("{account}E"));
    assert_eq!(r.body["recent"].as_array().unwrap().len(), 2);
    let notes = app
        .public(
            "GET",
            "/v1/account/notifications",
            Some(&company.owner),
            None,
        )
        .await;
    assert!(notes.body.to_string().contains("RKTQDM7W6S"));

    // A wrong secret looks like any unknown URL.
    let r = app
        .public(
            "POST",
            "/webhooks/mpesa-c2b/guess/confirmation",
            None,
            Some(c2b("X9", "800", &account)),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(app.count("SELECT COUNT(*) FROM paybill_payments").await, 2);
}

#[sqlx::test]
async fn unmatched_paybill_payments_need_two_people(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let account = account_number(&app, &company).await;

    confirm_paybill(&app, c2b("TYPO000001", "800", "ST9999999")).await;
    // Too large for a valid account: also waits for a person.
    confirm_paybill(&app, c2b("BIG0000001", "200000", &account)).await;
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
    let list = app.as_owner("GET", "/admin/paybill", None).await;
    assert_eq!(list.body.as_array().unwrap().len(), 2);
    let typo = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["trans_id"] == "TYPO000001")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let assign = json!({ "client_id": company.id, "channel": "sms", "note": "Customer called; typo in account" });
    let r = app
        .as_owner(
            "POST",
            &format!("/admin/paybill/{typo}/assign"),
            Some(assign),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        0,
        "a proposal adds nothing"
    );
    let approve = format!("/admin/paybill/{typo}/approve");
    assert_eq!(
        app.as_owner("POST", &approve, Some(json!({ "note": "me" })))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let (_, sub_admin) = app.create_staff("sub_admin").await;
    let r = app
        .admin(
            "POST",
            &approve,
            Some(&sub_admin),
            Some(json!({ "note": "checked statement" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    assert_eq!(
        app.admin(
            "POST",
            &approve,
            Some(&sub_admin),
            Some(json!({ "note": "again" }))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.as_owner(
            "POST",
            &format!("/admin/paybill/{typo}/returned"),
            Some(json!({ "note": "x" }))
        )
        .await
        .status,
        StatusCode::CONFLICT,
        "a credited payment can't be marked returned"
    );
    // Account managers can't touch payments.
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin("GET", "/admin/paybill", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

/// Owner adds a payment provider account and registers its IPN; returns
/// (account id, IPN secret).
async fn payment_provider(app: &TestApp, kind: &str, priority: i32) -> (String, String) {
    let id = add_provider(
        app,
        json!({ "name": format!("Payments {kind}"), "channel": "payments",
        "kind": kind, "priority": priority }),
    )
    .await;
    let r = app
        .as_owner("POST", &format!("/admin/providers/{id}/register-ipn"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let account_id: Uuid = id.parse().unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT secret_encrypted FROM provider_accounts WHERE id = $1")
            .bind(account_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    let secret = sms_email_platform::routing::decrypt_secret(
        &app.state.secrets,
        account_id,
        stored.as_deref(),
    )
    .unwrap();
    (id, secret["ipn_secret"].as_str().unwrap().to_string())
}

#[sqlx::test]
async fn card_payments_are_checked_with_the_provider_before_crediting(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let start = json!({ "channel": "sms", "credits": 1000, "email": "boss@acme.test" });
    // No payment provider yet.
    let r = app
        .public(
            "POST",
            "/v1/topups/card",
            Some(&company.owner),
            Some(start.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let (account, ipn_secret) = payment_provider(&app, "console", 10).await;
    let r = app
        .public(
            "POST",
            "/v1/topups/card",
            Some(&company.owner),
            Some(start.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["amount_kes"], 800);
    assert!(r.body["redirect_url"]
        .as_str()
        .unwrap()
        .starts_with("https://"));
    let payment_id = r.body["payment_id"].as_str().unwrap().to_string();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        0,
        "nothing until confirmed"
    );

    // A forged notification (wrong secret) is refused.
    let ipn = |secret: &str| {
        format!("/webhooks/pesapal/{account}/{secret}?OrderTrackingId=sim-{payment_id}&OrderMerchantReference={payment_id}&OrderNotificationType=IPNCHANGE")
    };
    assert_eq!(
        app.public("GET", &ipn("forged"), None, None).await.status,
        StatusCode::NOT_FOUND
    );

    // The real one: checked with the provider, then credited once.
    let r = app.public("GET", &ipn(&ipn_secret), None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["status"], 200);
    assert_eq!(r.body["orderTrackingId"], format!("sim-{payment_id}"));
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    app.public("GET", &ipn(&ipn_secret), None, None).await;
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    // The same notification POSTed as JSON (PesaPal does both): still once.
    let posted = json!({ "OrderTrackingId": format!("sim-{payment_id}"),
                         "OrderMerchantReference": payment_id, "OrderNotificationType": "IPNCHANGE" });
    let r = app
        .public(
            "POST",
            &format!("/webhooks/pesapal/{account}/{ipn_secret}"),
            None,
            Some(posted.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["orderTrackingId"], format!("sim-{payment_id}"));
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 1000);
    let r = app
        .public(
            "POST",
            &format!("/webhooks/pesapal/{account}/forged"),
            None,
            Some(posted),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Staff see card payments: by default only those needing review.
    let r = app.as_owner("GET", "/admin/card-payments", None).await;
    assert_eq!((r.status, r.body.clone()), (StatusCode::OK, json!([])));
    let r = app
        .as_owner("GET", "/admin/card-payments?status=succeeded", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body[0]["id"], payment_id.as_str(), "{:?}", r.body);
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/card/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "succeeded");

    // Who may pay: people with topups:create, never API keys or senders.
    let (_, sender) = app.add_member(&company, "sender").await;
    assert_eq!(
        app.public(
            "POST",
            "/v1/topups/card",
            Some(&sender),
            Some(start.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public("POST", "/v1/topups/card", Some(&company.key), Some(start))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn failed_card_payments_are_closed_by_the_reconciler(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    payment_provider(&app, "fail-permanent", 10).await;
    let r = app
        .public(
            "POST",
            "/v1/topups/card",
            Some(&company.owner),
            Some(json!({ "channel": "sms", "credits": 1000 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let payment_id = r.body["payment_id"].as_str().unwrap().to_string();

    use sms_email_platform::routes::payments::reconcile_card_payments;
    assert_eq!(
        reconcile_card_payments(&app.state).await.unwrap(),
        0,
        "too new to check"
    );
    sqlx::query("UPDATE card_payments SET created_at = now() - interval '2 minutes'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(reconcile_card_payments(&app.state).await.unwrap(), 1);
    let r = app
        .public(
            "GET",
            &format!("/v1/topups/card/{payment_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.body["status"], "failed");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
}

#[sqlx::test]
async fn payment_provider_accounts_are_checked(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let r = app
        .as_owner(
            "POST",
            "/admin/providers",
            Some(json!({ "name": "PesaPal", "channel": "payments",
            "kind": "pesapal", "settings": { "environment": "sandbox" } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.to_string().contains("consumer_key"));
    let r = app
        .as_owner(
            "POST",
            "/admin/providers",
            Some(json!({ "name": "AT", "channel": "payments",
            "kind": "africastalking" })),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "AT is not a payment provider here"
    );

    let r = app
        .as_owner(
            "POST",
            "/admin/providers",
            Some(json!({ "name": "PesaPal", "channel": "payments",
            "kind": "pesapal", "settings": { "environment": "sandbox" },
            "secret": { "consumer_key": "ck", "consumer_secret": "cs" } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(
        r.body["sending_order"], 1,
        "the first enabled payment account takes new payments"
    );
    assert_eq!(r.body["secret_fields"].as_array().unwrap().len(), 2);

    let console = add_provider(
        &app,
        json!({ "name": "Test payments", "channel": "payments", "kind": "console" }),
    )
    .await;
    let r = app
        .as_owner(
            "POST",
            &format!("/admin/providers/{console}/test"),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["credentials_ok"], true);
}

// ===========================================================================
// 26. Postpaid billing and invoices
// ===========================================================================

async fn set_billing(app: &TestApp, company: &Company, body: Value) -> Reply {
    app.as_owner(
        "PUT",
        &format!("/admin/clients/{}/billing", company.id),
        Some(body),
    )
    .await
}

/// Moves every ledger line into last month (Kenyan time).
async fn move_usage_to_last_month(app: &TestApp) {
    sqlx::query(
        "UPDATE credit_transactions SET created_at =
           (date_trunc('month', now() AT TIME ZONE 'Africa/Nairobi') - interval '10 days') AT TIME ZONE 'Africa/Nairobi'",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[sqlx::test]
async fn postpaid_companies_send_up_to_their_credit_limit(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let three = ["+254712345671", "+254712345672", "+254712345673"];
    assert_eq!(
        app.send_sms(&company.key, &three, "hi").await.status,
        StatusCode::PAYMENT_REQUIRED
    );

    let r = set_billing(
        &app,
        &company,
        json!({ "mode": "postpaid", "sms_credit_limit": 5 }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        app.send_sms(&company.key, &three, "hi").await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, -3);
    // Only 2 left within the limit.
    let r = app.send_sms(&company.key, &three, "again").await;
    assert_eq!(r.status, StatusCode::PAYMENT_REQUIRED);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        -3,
        "nothing charged"
    );

    let account = app
        .public("GET", "/v1/account", Some(&company.owner), None)
        .await;
    assert_eq!(account.body["billing_mode"], "postpaid");
    assert_eq!(account.body["sms_credit_limit"], 5);
    // Back to prepaid (or a limit below what's used) is refused while they owe.
    assert_eq!(
        set_billing(&app, &company, json!({ "mode": "prepaid" }))
            .await
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        set_billing(
            &app,
            &company,
            json!({ "mode": "postpaid", "sms_credit_limit": 2 })
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        set_billing(&app, &company, json!({ "mode": "weekly" }))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let (_, manager) = app.create_staff("account_manager").await;
    let r = app
        .admin(
            "PUT",
            &format!("/admin/clients/{}/billing", company.id),
            Some(&manager),
            Some(json!({ "mode": "postpaid", "sms_credit_limit": 1000000 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn postpaid_usage_is_invoiced_monthly_and_restored_when_paid(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let prepaid = app.create_company("Prepaid Co").await;
    set_billing(
        &app,
        &company,
        json!({ "mode": "postpaid", "sms_credit_limit": 1000, "payment_terms_days": 7 }),
    )
    .await;
    let ten: Vec<String> = (0..10).map(|i| format!("+2547123456{i:02}")).collect();
    let to: Vec<&str> = ten.iter().map(String::as_str).collect();
    assert_eq!(
        app.send_sms(&company.key, &to, "hi").await.status,
        StatusCode::ACCEPTED
    );
    // A prepaid company's usage is never invoiced.
    app.top_up(&prepaid.id, "sms", 10).await;
    app.send_sms(&prepaid.key, &to, "hi").await;
    move_usage_to_last_month(&app).await;

    use sms_email_platform::routes::invoices::run_billing;
    assert_eq!(run_billing(&app.state).await.unwrap(), (1, 0));
    assert_eq!(
        run_billing(&app.state).await.unwrap(),
        (0, 0),
        "one invoice per month"
    );

    let list = app
        .public("GET", "/v1/invoices", Some(&company.owner), None)
        .await;
    assert_eq!(list.status, StatusCode::OK);
    let invoice = list.body[0].clone();
    assert_eq!(invoice["sms_credits"], 10);
    assert_eq!(invoice["sms_price_cents"], 80);
    assert_eq!(invoice["amount_kes"], 8);
    assert_eq!(invoice["status"], "issued");
    assert!(invoice["number"].as_str().unwrap().starts_with("INV-"));
    let id = invoice["id"].as_str().unwrap().to_string();
    assert_eq!(
        app.public("GET", "/v1/invoices", Some(&prepaid.owner), None)
            .await
            .body
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Other companies can't read it; senders can't read invoices at all.
    assert_eq!(
        app.public(
            "GET",
            &format!("/v1/invoices/{id}"),
            Some(&prepaid.owner),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    let (_, sender) = app.add_member(&company, "sender").await;
    assert_eq!(
        app.public("GET", "/v1/invoices", Some(&sender), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Overdue: one reminder.
    sqlx::query("UPDATE invoices SET due_at = now() - interval '1 day'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(run_billing(&app.state).await.unwrap(), (0, 1));
    assert_eq!(run_billing(&app.state).await.unwrap(), (0, 0));
    let notes = app
        .public(
            "GET",
            "/v1/account/notifications",
            Some(&company.owner),
            None,
        )
        .await;
    assert!(notes.body.to_string().contains("overdue"));
    let staff_list = app.as_owner("GET", "/admin/invoices", None).await;
    assert_eq!(staff_list.body[0]["overdue"], true);

    // Paid: the used credits come back.
    assert_eq!(app.balance(&company.id, Channel::Sms).await, -10);
    let r = app
        .as_owner(
            "POST",
            &format!("/admin/invoices/{id}/mark-paid"),
            Some(json!({ "reference": "BANK-123" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 0);
    assert_eq!(
        app.as_owner(
            "POST",
            &format!("/admin/invoices/{id}/mark-paid"),
            Some(json!({ "reference": "BANK-123" }))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.as_owner(
            "POST",
            &format!("/admin/invoices/{id}/void"),
            Some(json!({ "note": "x" }))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    let statement = app
        .public(
            "GET",
            "/v1/account/transactions",
            Some(&company.owner),
            None,
        )
        .await;
    assert!(statement.body.to_string().contains("invoice:INV-"));
}

// ===========================================================================
// 27. Self-service sign-up
// ===========================================================================

/// Plants a known verification token for a user (the real one is only emailed).
async fn plant_verification_token(app: &TestApp, email: &str, token: &str, valid: &str) {
    sqlx::query(&format!(
        "INSERT INTO email_verifications (token_hash, user_id, expires_at)
         SELECT $1, id, now() + interval '{valid}' FROM client_users WHERE lower(email) = $2"
    ))
    .bind(sms_email_platform::auth::hash_token(token))
    .bind(email)
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[sqlx::test]
async fn sign_up_then_verify_email_then_log_in(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.signup_free_sms_credits = 20;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let email = "founder@newco.test";
    let password = "a-long-new-passphrase-1";
    let r = app
        .public("POST", "/v1/signup", None, Some(json!({
            "company_name": "NewCo", "owner_name": "Founder", "email": email, "password": password })))
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM clients WHERE signed_up_via = 'self'")
            .await,
        1
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM email_verifications").await,
        1,
        "a link was sent"
    );

    // Not verified yet: the right password gets a clear message, not a session.
    let login = || {
        app.public(
            "POST",
            "/v1/auth/login",
            None,
            Some(json!({ "email": email, "password": password })),
        )
    };
    let r = login().await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.to_string().contains("verify your email"));

    let verify = |token: &str| {
        app.public(
            "POST",
            "/v1/signup/verify",
            None,
            Some(json!({ "token": token })),
        )
    };
    assert_eq!(verify("ver_wrong").await.status, StatusCode::BAD_REQUEST);
    plant_verification_token(&app, email, "ver_expired", "-1 hour").await;
    assert_eq!(verify("ver_expired").await.status, StatusCode::BAD_REQUEST);
    plant_verification_token(&app, email, "ver_good", "1 hour").await;
    let r = verify("ver_good").await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        verify("ver_good").await.status,
        StatusCode::BAD_REQUEST,
        "links work once"
    );

    let r = login().await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let token = r.body["token"].as_str().unwrap().to_string();
    let me = app.public("GET", "/v1/me", Some(&token), None).await;
    assert_eq!(me.body["actor"]["role"], "owner");
    let account = app.public("GET", "/v1/account", Some(&token), None).await;
    assert_eq!(
        account.body["sms_credits"], 20,
        "starter credits after verifying"
    );
}

#[sqlx::test]
async fn sign_up_never_reveals_who_has_an_account(pool: PgPool) {
    let app = TestApp::new(pool).await;
    app.create_company("Acme").await;
    let existing: String = sqlx::query_scalar("SELECT email FROM client_users LIMIT 1")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let before = app.count("SELECT COUNT(*) FROM clients").await;
    let r = app
        .public("POST", "/v1/signup", None, Some(json!({
            "company_name": "Copycat", "owner_name": "X", "email": existing, "password": "another-long-passphrase" })))
        .await;
    assert_eq!(
        r.status,
        StatusCode::ACCEPTED,
        "same answer as a new sign-up"
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM clients").await,
        before,
        "nothing created"
    );

    let r = app
        .public(
            "POST",
            "/v1/signup/resend",
            None,
            Some(json!({ "email": "nobody@nowhere.test" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);

    for bad in [
        json!({ "company_name": "X", "owner_name": "Y", "email": "not-an-email", "password": "a-long-new-passphrase-1" }),
        json!({ "company_name": "X", "owner_name": "Y", "email": "a@b.test", "password": "short" }),
        json!({ "company_name": "", "owner_name": "Y", "email": "a@b.test", "password": "a-long-new-passphrase-1" }),
    ] {
        assert_eq!(
            app.public("POST", "/v1/signup", None, Some(bad.clone()))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[sqlx::test]
async fn sign_up_can_be_switched_off(pool: PgPool) {
    let mut config = Config::test_defaults();
    config.self_signup = false;
    let app = TestApp::with(pool, config, SmsProvider::Console, EmailProvider::Console).await;
    let r = app
        .public("POST", "/v1/signup", None, Some(json!({
            "company_name": "NewCo", "owner_name": "F", "email": "f@n.test", "password": "a-long-new-passphrase-1" })))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

// ===========================================================================
// 28. Sending from a company's own email domain
// ===========================================================================

#[sqlx::test]
async fn companies_send_from_their_own_verified_domain(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    app.top_up(&company.id, "email", 10).await;
    let email = |from: &str| json!({ "to": ["someone@example.com"], "subject": "Receipt", "body": "Thanks", "from": from });

    // Add: DKIM records come back; the domain is normalised.
    let r = app
        .public(
            "POST",
            "/v1/email-domains",
            Some(&company.owner),
            Some(json!({ "domain": " Acme.CO.ke. " })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["domain"], "acme.co.ke");
    assert_eq!(r.body["status"], "pending");
    let records = r.body["dns_records"].as_array().unwrap();
    assert_eq!(
        records.iter().filter(|rec| rec["type"] == "CNAME").count(),
        3
    );
    assert!(records[0]["name"]
        .as_str()
        .unwrap()
        .ends_with("._domainkey.acme.co.ke"));
    let id = r.body["id"].as_str().unwrap().to_string();

    // Not verified yet: can't send from it.
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email("billing@acme.co.ke")),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = app
        .public(
            "POST",
            &format!("/v1/email-domains/{id}/check"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["status"], "verified");

    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email("Billing@Acme.co.ke")),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let from: Option<String> = sqlx::query_scalar("SELECT from_address FROM batches")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(from.as_deref(), Some("billing@acme.co.ke"));
    assert_eq!(
        worker::run_once(&app.state, Channel::Email).await.unwrap(),
        1
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent'")
            .await,
        1
    );
    // Other domains, and other companies' domains, are refused.
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email("me@gmail.com")),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&other.key),
            Some(email("billing@acme.co.ke")),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "POST",
            "/v1/email-domains",
            Some(&other.owner),
            Some(json!({ "domain": "acme.co.ke" })),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "a domain belongs to one company"
    );

    // Who may manage domains: people with domains:manage, never API keys.
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let (_, developer) = app.add_member(&company, "developer").await;
    let add = json!({ "domain": "mail.acme.co.ke" });
    assert_eq!(
        app.public(
            "POST",
            "/v1/email-domains",
            Some(&viewer),
            Some(add.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public(
            "POST",
            "/v1/email-domains",
            Some(&company.key),
            Some(add.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.public("POST", "/v1/email-domains", Some(&developer), Some(add))
            .await
            .status,
        StatusCode::CREATED
    );
    for bad in ["localhost", "not a domain", "https://acme.com"] {
        let r = app
            .public(
                "POST",
                "/v1/email-domains",
                Some(&company.owner),
                Some(json!({ "domain": bad })),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // Removed: no more sending from it.
    let r = app
        .public(
            "DELETE",
            &format!("/v1/email-domains/{id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app
        .public(
            "POST",
            "/v1/email",
            Some(&company.key),
            Some(email("billing@acme.co.ke")),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

// ===========================================================================
// 29. Two-way SMS, keywords and one-time codes
// ===========================================================================

async fn inbound_sms(
    app: &TestApp,
    secret: &str,
    to: &str,
    from: &str,
    text: &str,
    id: &str,
) -> Reply {
    let body = sms_email_platform::providers::form_encode(&[
        ("to", to),
        ("from", from),
        ("text", text),
        ("id", id),
    ]);
    let request = Request::builder()
        .method("POST")
        .uri(format!("/webhooks/africastalking-inbound/{secret}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    send(&app.public, request).await
}

#[sqlx::test]
async fn inbox_filters_pages_and_replies_from_the_number_texted(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 10).await;
    let r = app
        .as_owner(
            "POST",
            "/admin/inbound-numbers",
            Some(json!({ "number": "+254711000001", "kind": "longcode", "client_id": company.id })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    for (from, id) in [("+254700000003", "ATin-a"), ("+254700000004", "ATin-b")] {
        let r = inbound_sms(&app, DELIVERY_SECRET, "+254711000001", from, "hello", id).await;
        assert_eq!(r.body["action"], "received", "{:?}", r.body);
    }

    // One person's messages, typed the local way.
    let r = app
        .public(
            "GET",
            "/v1/inbound?from=0700000003",
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let list = r.body.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["channel"], "sms");
    assert_eq!(list[0]["premium"], false);
    let inbound_id = list[0]["id"].as_i64().unwrap();
    // Older pages.
    let all = app
        .public("GET", "/v1/inbound?limit=1", Some(&company.key), None)
        .await;
    let newest = all.body[0]["id"].as_i64().unwrap();
    let older = app
        .public(
            "GET",
            &format!("/v1/inbound?before_id={newest}"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(older.body.as_array().unwrap().len(), 1);

    // Reply: from the number they texted, charged like any SMS.
    let r = app
        .public(
            "POST",
            &format!("/v1/inbound/{inbound_id}/reply"),
            Some(&company.key),
            Some(json!({ "message": "Thanks, we'll call you." })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let (recipient, sender): (String, Option<String>) = sqlx::query_as(
        "SELECT m.recipient, b.sender_id FROM messages m JOIN batches b ON b.id = m.batch_id
         ORDER BY m.id DESC LIMIT 1",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(recipient, "+254700000003");
    assert_eq!(sender.as_deref(), Some("+254711000001"));
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);

    // Someone else's message can't be answered.
    let other = app.create_company("Other").await;
    let r = app
        .public(
            "POST",
            &format!("/v1/inbound/{inbound_id}/reply"),
            Some(&other.key),
            Some(json!({ "message": "hi" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn inbound_sms_is_routed_by_number_and_keyword(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    app.top_up(&company.id, "sms", 10).await;
    for body in [
        json!({ "number": "22384", "kind": "shortcode" }),
        json!({ "number": "+254711000001", "kind": "longcode", "client_id": other.id }),
    ] {
        let r = app
            .as_owner("POST", "/admin/inbound-numbers", Some(body))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    }
    let numbers = app
        .public("GET", "/v1/inbound-numbers", Some(&company.owner), None)
        .await;
    assert_eq!(
        numbers.body.as_array().unwrap().len(),
        1,
        "only the shared shortcode"
    );

    let group = app
        .public(
            "POST",
            "/v1/groups",
            Some(&company.key),
            Some(json!({ "name": "Subscribers" })),
        )
        .await;
    let group_id = group.body["id"].as_str().unwrap().to_string();
    let r = app
        .public(
            "POST",
            "/v1/keywords",
            Some(&company.key),
            Some(json!({
            "number": "22384", "keyword": "acme", "auto_reply": "Thanks for joining Acme!",
            "subscribe_group_id": group_id })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["keyword"], "ACME");
    let taken = app
        .public(
            "POST",
            "/v1/keywords",
            Some(&other.key),
            Some(json!({ "number": "22384", "keyword": "ACME" })),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    let reserved = app
        .public(
            "POST",
            "/v1/keywords",
            Some(&other.key),
            Some(json!({ "number": "22384", "keyword": "STOP" })),
        )
        .await;
    assert_eq!(reserved.status, StatusCode::BAD_REQUEST);
    // A company can't put keywords on another company's dedicated number.
    let r = app
        .public(
            "POST",
            "/v1/keywords",
            Some(&company.key),
            Some(json!({ "number": "+254711000001", "keyword": "HI" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Webhook so the company hears about replies.
    let r = app
        .public("POST", "/v1/webhooks", Some(&company.owner),
            Some(json!({ "url": "https://hooks.example.com/stemic", "events": ["message.received"] })))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);

    // "Acme join": subscribed, auto-replied from the shortcode, webhook queued.
    let r = inbound_sms(
        &app,
        DELIVERY_SECRET,
        "22384",
        "+254700000001",
        "Acme join",
        "ATin-1",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["action"], "subscribed");
    assert_eq!(
        app.count("SELECT COUNT(*) FROM contact_group_members")
            .await,
        1
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM batches WHERE sender_id = '22384'")
            .await,
        1
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        9,
        "the reply is charged"
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM webhook_deliveries WHERE event = 'message.received'")
            .await,
        1
    );
    // The same delivery twice is stored once.
    let r = inbound_sms(
        &app,
        DELIVERY_SECRET,
        "22384",
        "+254700000001",
        "Acme join",
        "ATin-1",
    )
    .await;
    assert_eq!(r.body["action"], "duplicate");

    // STOP ACME: opted out, no reply, and future sends skip them.
    let r = inbound_sms(
        &app,
        DELIVERY_SECRET,
        "22384",
        "+254700000001",
        "stop acme",
        "ATin-2",
    )
    .await;
    assert_eq!(r.body["action"], "opted_out");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
    let r = app
        .send_sms(&company.key, &["+254700000001"], "promo")
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "opted out: {:?}", r.body);

    // Unknown keyword: kept, but nobody's.
    let r = inbound_sms(
        &app,
        DELIVERY_SECRET,
        "22384",
        "+254700000002",
        "hello there",
        "ATin-3",
    )
    .await;
    assert_eq!(r.body["action"], "unmatched");
    // Dedicated number: everything goes to its company.
    let r = inbound_sms(
        &app,
        DELIVERY_SECRET,
        "+254711000001",
        "+254700000003",
        "hi",
        "ATin-4",
    )
    .await;
    assert_eq!(r.body["action"], "received");
    let theirs = app
        .public("GET", "/v1/inbound", Some(&other.key), None)
        .await;
    assert_eq!(theirs.body.as_array().unwrap().len(), 1);
    let mine = app
        .public("GET", "/v1/inbound", Some(&company.key), None)
        .await;
    assert_eq!(mine.body.as_array().unwrap().len(), 2);
    let keywords = app
        .public("GET", "/v1/keywords", Some(&company.key), None)
        .await;
    assert_eq!(keywords.body[0]["messages"], 2);

    // Forged deliveries are refused.
    let r = inbound_sms(
        &app,
        "guess",
        "22384",
        "+254700000009",
        "Acme join",
        "ATin-5",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn one_time_codes_are_sent_checked_once_and_rate_limited(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    app.top_up(&company.id, "sms", 50).await;
    let send_otp = async |to: &str| {
        app.public(
            "POST",
            "/v1/otp/send",
            Some(&company.key),
            Some(json!({ "channel": "sms", "to": to })),
        )
        .await
    };
    let verify = async |id: &str, code: &str| {
        app.public(
            "POST",
            "/v1/otp/verify",
            Some(&company.key),
            Some(json!({ "otp_id": id, "code": code })),
        )
        .await
    };
    /// Replaces the (unknown) emailed code with one the test knows.
    async fn plant(app: &TestApp, id: &str, code: &str) {
        let otp_id: Uuid = id.parse().unwrap();
        sqlx::query("UPDATE otps SET code_hash = $2 WHERE id = $1")
            .bind(otp_id)
            .bind(sms_email_platform::routes::otp::hash_for_tests(
                otp_id, code,
            ))
            .execute(&app.state.db)
            .await
            .unwrap();
    }

    let r = send_otp("+254712345678").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    let id = r.body["otp_id"].as_str().unwrap().to_string();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        49,
        "charged like any SMS"
    );
    let code_in_db: String = sqlx::query_scalar("SELECT code_hash FROM otps")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let body: String = sqlx::query_scalar("SELECT body FROM batches")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert!(body.starts_with("Your verification code is "));
    assert!(!code_in_db.contains(&body[26..32]), "only a hash is stored");
    // Sent ahead of bulk traffic: due right away.
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE next_attempt_at <= now()")
            .await,
        1
    );

    plant(&app, &id, "123456").await;
    let r = verify(&id, "000000").await;
    assert_eq!(
        (r.body["valid"].clone(), r.body["attempts_left"].clone()),
        (json!(false), json!(4))
    );
    assert_eq!(verify(&id, "123456").await.body["valid"], true);
    assert_eq!(verify(&id, "123456").await.body["reason"], "already used");
    // Another company can't check it.
    let r = app
        .public(
            "POST",
            "/v1/otp/verify",
            Some(&other.key),
            Some(json!({ "otp_id": id, "code": "123456" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Expired.
    let id2 = send_otp("+254712345678").await.body["otp_id"]
        .as_str()
        .unwrap()
        .to_string();
    plant(&app, &id2, "111111").await;
    sqlx::query("UPDATE otps SET expires_at = now() - interval '1 second' WHERE id = $1::uuid")
        .bind(&id2)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(verify(&id2, "111111").await.body["reason"], "expired");

    // Five wrong guesses kill the code.
    let id3 = send_otp("+254712345678").await.body["otp_id"]
        .as_str()
        .unwrap()
        .to_string();
    plant(&app, &id3, "222222").await;
    for _ in 0..5 {
        verify(&id3, "999999").await;
    }
    assert_eq!(
        verify(&id3, "222222").await.body["reason"],
        "too many attempts"
    );

    // At most 5 codes per destination per 15 minutes.
    for _ in 0..2 {
        assert_eq!(send_otp("+254712345678").await.status, StatusCode::ACCEPTED);
    }
    assert_eq!(
        send_otp("+254712345678").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        send_otp("+254712345679").await.status,
        StatusCode::ACCEPTED,
        "per destination"
    );

    // Checks on the request.
    for bad in [
        json!({ "channel": "sms", "to": "+254700000000", "length": 3 }),
        json!({ "channel": "sms", "to": "+254700000000", "message": "no code here" }),
        json!({ "channel": "sms", "to": "not a phone" }),
        json!({ "channel": "sms", "to": "+254700000000", "ttl_seconds": 10 }),
    ] {
        let r = app
            .public(
                "POST",
                "/v1/otp/send",
                Some(&company.key),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let r = app
        .public(
            "POST",
            "/v1/otp/send",
            Some(&viewer),
            Some(json!({ "channel": "sms", "to": "+254700000000" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

// ===========================================================================
// 30. WhatsApp: templates, sending, Meta's webhook
// ===========================================================================

/// Signs a body the way Meta does (X-Hub-Signature-256).
fn meta_signature(app_secret: &str, body: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(app_secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[sqlx::test]
async fn whatsapp_templates_sending_statuses_and_replies(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;

    // No WhatsApp account yet: templates can't be registered.
    let template = json!({
        "name": "order_shipped", "language": "en", "category": "utility",
        "body": "Hi {{1}}, order {{2}} is on its way.", "examples": ["Jane", "A42"]
    });
    let r = app
        .public(
            "POST",
            "/v1/whatsapp/templates",
            Some(&company.key),
            Some(template.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.body);

    let account = add_provider(
        &app,
        json!({
            "name": "WhatsApp (test)", "channel": "whatsapp", "kind": "console",
            "secret": { "app_secret": "meta-app-secret", "verify_token": "verify-me" },
            "priority": 10
        }),
    )
    .await;

    // Template checks.
    for bad in [
        json!({ "name": "Bad Name", "language": "en", "category": "utility", "body": "x" }),
        json!({ "name": "ok", "language": "english", "category": "utility", "body": "x" }),
        json!({ "name": "ok", "language": "en", "category": "spam", "body": "x" }),
        json!({ "name": "ok", "language": "en", "category": "utility", "body": "Hi {{2}}", "examples": ["a"] }),
        json!({ "name": "ok", "language": "en", "category": "utility", "body": "Hi {{1}}" }),
    ] {
        let r = app
            .public(
                "POST",
                "/v1/whatsapp/templates",
                Some(&company.key),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = app
        .public(
            "POST",
            "/v1/whatsapp/templates",
            Some(&company.key),
            Some(template.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["status"], "approved");
    assert_eq!(r.body["param_count"], 2);
    let template_id = r.body["id"].as_str().unwrap().to_string();
    let meta_name: String = sqlx::query_scalar("SELECT meta_name FROM whatsapp_templates")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert!(meta_name.starts_with('c') && meta_name.ends_with("_order_shipped"));
    // Same name again: conflict. Another language: fine. Another company: fine.
    let r = app
        .public(
            "POST",
            "/v1/whatsapp/templates",
            Some(&company.key),
            Some(template.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let mut swahili = template.clone();
    swahili["language"] = json!("sw");
    let r = app
        .public(
            "POST",
            "/v1/whatsapp/templates",
            Some(&company.key),
            Some(swahili),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let r = app
        .public(
            "POST",
            "/v1/whatsapp/templates",
            Some(&other.key),
            Some(template.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let mine = app
        .public("GET", "/v1/whatsapp/templates", Some(&company.key), None)
        .await;
    assert_eq!(mine.body.as_array().unwrap().len(), 2);
    let r = app
        .public(
            "POST",
            &format!("/v1/whatsapp/templates/{template_id}/refresh"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = app
        .public(
            "POST",
            &format!("/v1/whatsapp/templates/{template_id}/refresh"),
            Some(&other.key),
            None,
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "other companies' templates are hidden"
    );

    // Sending needs WhatsApp credits.
    let send_body = json!({
        "to": ["+254712000001", "+254712000002"], "template_id": template_id,
        "params": ["friend", "A1"],
        "per_recipient": { "+254712000002": ["Jane", "A42"] }
    });
    let r = app
        .public(
            "POST",
            "/v1/whatsapp",
            Some(&company.key),
            Some(send_body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYMENT_REQUIRED, "{:?}", r.body);
    app.top_up(&company.id, "whatsapp", 10).await;
    // Wrong number of values, someone else's template, the plain SMS route.
    let r = app
        .public(
            "POST",
            "/v1/whatsapp",
            Some(&company.key),
            Some(json!({ "to": ["+254712000001"], "template_id": template_id, "params": ["only one"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "POST",
            "/v1/whatsapp",
            Some(&other.key),
            Some(send_body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .public(
            "POST",
            "/v1/send",
            Some(&company.key),
            Some(json!({ "channel": "whatsapp", "to": ["+254712000001"], "message": "hi" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.body);
    // Viewers can't send.
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let r = app
        .public(
            "POST",
            "/v1/whatsapp",
            Some(&viewer),
            Some(send_body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = app
        .public("POST", "/v1/whatsapp", Some(&company.key), Some(send_body))
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(
        app.balance(&company.id, Channel::Whatsapp).await,
        8,
        "utility: 1 credit each"
    );
    let personal: String =
        sqlx::query_scalar("SELECT body_override FROM messages WHERE recipient = '+254712000002'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(personal, "Hi Jane, order A42 is on its way.");

    assert_eq!(
        worker::run_once(&app.state, Channel::Whatsapp)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM messages WHERE status = 'sent' AND provider_message_id LIKE 'wamid.%'")
            .await,
        2
    );
    let wamid: String = sqlx::query_scalar(
        "SELECT provider_message_id FROM messages WHERE recipient = '+254712000001'",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();

    // Meta's URL check.
    let verify = |token: &str| {
        format!(
            "/webhooks/whatsapp/{account}?hub.mode=subscribe&hub.verify_token={token}&hub.challenge=abc-challenge"
        )
    };
    let r = app.public("GET", &verify("verify-me"), None, None).await;
    assert_eq!(
        (r.status, r.body.clone()),
        (StatusCode::OK, json!("abc-challenge"))
    );
    let r = app.public("GET", &verify("wrong"), None, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // A delivery status and a reply, signed by Meta.
    let payload = json!({ "entry": [{ "changes": [{ "value": {
        "metadata": { "display_phone_number": "254700111222" },
        "statuses": [{ "id": wamid, "status": "read" }],
        "messages": [{ "from": "254712000001", "id": "wamid.reply-1", "text": { "body": "Thanks!" } }]
    } }] }] });
    let text = payload.to_string();
    let uri = format!("/webhooks/whatsapp/{account}");
    let signed = meta_signature("meta-app-secret", &text);
    let r = send(
        &app.public,
        build(
            "POST",
            &uri,
            None,
            Some(&payload),
            &[("x-hub-signature-256", &signed)],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body, json!({ "statuses": 1, "replies": 1 }));
    let status: Option<String> =
        sqlx::query_scalar("SELECT delivery_status FROM messages WHERE provider_message_id = $1")
            .bind(&wamid)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(status.as_deref(), Some("delivered"));
    let inbound = app
        .public("GET", "/v1/inbound", Some(&company.key), None)
        .await;
    assert_eq!(inbound.body[0]["text"], "Thanks!");
    assert_eq!(inbound.body[0]["from_number"], "+254712000001");
    let theirs = app
        .public("GET", "/v1/inbound", Some(&other.key), None)
        .await;
    assert_eq!(theirs.body.as_array().unwrap().len(), 0);
    // Meta retries: stored once.
    let r = send(
        &app.public,
        build(
            "POST",
            &uri,
            None,
            Some(&payload),
            &[("x-hub-signature-256", &signed)],
        ),
    )
    .await;
    assert_eq!(r.body, json!({ "statuses": 0, "replies": 0 }));

    // Forged or unsigned: refused.
    let forged = meta_signature("guess", &text);
    for headers in [vec![("x-hub-signature-256", forged.as_str())], vec![]] {
        let r = send(
            &app.public,
            build("POST", &uri, None, Some(&payload), &headers),
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
}

// ===========================================================================
// 31. USSD menus and surveys
// ===========================================================================

/// One request from Africa's Talking's USSD gateway; returns the plain-text reply.
async fn ussd(app: &TestApp, session: &str, code: &str, phone: &str, text: &str) -> String {
    let body = sms_email_platform::providers::form_encode(&[
        ("sessionId", session),
        ("serviceCode", code),
        ("phoneNumber", phone),
        ("text", text),
        ("networkCode", "63902"),
    ]);
    let request = Request::builder()
        .method("POST")
        .uri(format!("/webhooks/africastalking-ussd/{DELIVERY_SECRET}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let r = send(&app.public, request).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    r.body.as_str().unwrap().to_string()
}

fn menu_flow() -> Value {
    json!({ "start": "home", "nodes": {
        "home": { "type": "menu", "text": "Acme", "save_as": "choice", "options": [
            { "label": "Register", "next": "name", "value": "register" },
            { "label": "Help", "next": "help" } ] },
        "name": { "type": "input", "text": "Your name?", "save_as": "name", "next": "age" },
        "age":  { "type": "input", "text": "Your age?", "save_as": "age", "kind": "number", "next": "done",
                  "branches": [ { "when": { "op": "lt", "value": 18 }, "next": "young" } ] },
        "young": { "type": "end", "text": "Sorry {{name}}, adults only." },
        "done": { "type": "end", "text": "Welcome {{name}}!" },
        "help": { "type": "end", "text": "Call 0700 000 000" } } })
}

#[sqlx::test]
async fn ussd_menus_are_built_simulated_and_answered(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;

    // Broken definitions are explained.
    let mut broken = menu_flow();
    broken["nodes"]["home"]["options"][0]["next"] = json!("nowhere");
    let r = app
        .public(
            "POST",
            "/v1/flows",
            Some(&company.key),
            Some(json!({ "name": "Main", "kind": "ussd", "definition": broken })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.to_string().contains("nowhere"), "{:?}", r.body);

    let r = app
        .public(
            "POST",
            "/v1/flows",
            Some(&company.key),
            Some(json!({ "name": "Main", "kind": "ussd", "definition": menu_flow() })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["status"], "draft");
    let flow_id = r.body["id"].as_str().unwrap().to_string();
    let flow_uri = format!("/v1/flows/{flow_id}");

    // The simulator walks it like a phone, without charging.
    let sim = async |session: Option<Value>, input: Option<&str>| {
        let mut body = json!({});
        if let Some(s) = session {
            body["session"] = s;
        }
        if let Some(i) = input {
            body["input"] = json!(i);
        }
        let r = app
            .public(
                "POST",
                &format!("{flow_uri}/simulate"),
                Some(&company.key),
                Some(body),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        r.body
    };
    let s = sim(None, None).await;
    assert_eq!(s["ussd"], "CON Acme\n1. Register\n2. Help");
    let s = sim(Some(s["session"].clone()), Some("1")).await;
    assert_eq!(s["text"], "Your name?");
    let s = sim(Some(s["session"].clone()), Some("Jane")).await;
    let s = sim(Some(s["session"].clone()), Some("12")).await;
    assert_eq!(s["ussd"], "END Sorry Jane, adults only.");

    // Staff give out the code; the company points it at the menu.
    let r = app
        .as_owner(
            "POST",
            "/admin/ussd-codes",
            Some(json!({ "code": "384*12", "client_id": company.id })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .as_owner(
            "POST",
            "/admin/ussd-codes",
            Some(json!({ "code": "*384*12#", "client_id": company.id })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let assign = json!({ "code": "*384*12#", "flow_id": flow_id });
    let r = app
        .public(
            "POST",
            "/v1/ussd-codes/assign",
            Some(&other.key),
            Some(assign.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "not their flow or code");
    let r = app
        .public(
            "POST",
            "/v1/ussd-codes/assign",
            Some(&company.key),
            Some(assign),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let codes = app
        .public("GET", "/v1/ussd-codes", Some(&company.key), None)
        .await;
    assert_eq!(codes.body[0]["flow_name"], "Main");

    // Still a draft: callers are turned away.
    assert_eq!(
        ussd(&app, "S0", "*384*12#", "+254712000001", "").await,
        "END This service is not available right now."
    );
    let r = app
        .public(
            "PATCH",
            &flow_uri,
            Some(&company.key),
            Some(json!({ "status": "live" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // Live, but no SMS credits: each session costs one.
    assert_eq!(
        ussd(&app, "S1", "*384*12#", "+254712000001", "").await,
        "END This service is not available right now."
    );
    app.top_up(&company.id, "sms", 5).await;
    let phone = "+254712000001";
    assert_eq!(
        ussd(&app, "S2", "*384*12#", phone, "").await,
        "CON Acme\n1. Register\n2. Help"
    );
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 4);
    assert!(ussd(&app, "S2", "*384*12#", phone, "9")
        .await
        .starts_with("CON Invalid choice."));
    assert_eq!(
        ussd(&app, "S2", "*384*12#", phone, "9*1").await,
        "CON Your name?"
    );
    // A repeated request (same text) doesn't move things on twice.
    assert_eq!(
        ussd(&app, "S2", "*384*12#", phone, "9*1").await,
        "CON Your name?"
    );
    assert_eq!(
        ussd(&app, "S2", "*384*12#", phone, "9*1*Jane").await,
        "CON Your age?"
    );
    assert_eq!(
        ussd(&app, "S2", "*384*12#", phone, "9*1*Jane*30").await,
        "END Welcome Jane!"
    );
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        4,
        "charged once per session"
    );
    // Dialling straight through (*384*12*2#) gives all answers at once.
    assert_eq!(
        ussd(&app, "S3", "*384*12#", "+254712000002", "2").await,
        "END Call 0700 000 000"
    );
    // Unknown codes.
    assert_eq!(
        ussd(&app, "S4", "*999#", phone, "").await,
        "END This service is not available right now."
    );

    let results = app
        .public(
            "GET",
            &format!("{flow_uri}/results"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(results.body["completed"], 2, "{:?}", results.body);
    assert_eq!(
        results.body["answers"]["choice"]["top"][0],
        json!({ "value": "Help", "count": 1 })
    );
    let sessions = app
        .public(
            "GET",
            &format!("{flow_uri}/sessions?status=completed"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(sessions.body.as_array().unwrap().len(), 2);
    assert_eq!(
        sessions.body[1]["answers"],
        json!({ "choice": "register", "name": "Jane", "age": "30" })
    );

    // Abandoned sessions expire.
    ussd(&app, "S5", "*384*12#", phone, "").await;
    sqlx::query("UPDATE flow_sessions SET updated_at = now() - interval '10 minutes' WHERE provider_session_id = 'at:S5'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(routes::flows::expire_sessions(&app.state).await.unwrap(), 1);
    assert_eq!(
        ussd(&app, "S5", "*384*12#", phone, "1").await,
        "END Session ended."
    );

    // Used flows can't be deleted; viewers can read but not build; others can't see it.
    let r = app
        .public("DELETE", &flow_uri, Some(&company.key), None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let (_, viewer) = app.add_member(&company, "viewer").await;
    assert_eq!(
        app.public("GET", &flow_uri, Some(&viewer), None)
            .await
            .status,
        StatusCode::OK
    );
    let r = app
        .public(
            "PATCH",
            &flow_uri,
            Some(&viewer),
            Some(json!({ "status": "closed" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.public("GET", &flow_uri, Some(&other.key), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Forged gateway calls.
    let request = Request::builder()
        .method("POST")
        .uri("/webhooks/africastalking-ussd/guess")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "sessionId=x&serviceCode=*384*12%23&phoneNumber=%2B254700000000&text=",
        ))
        .unwrap();
    assert_eq!(
        send(&app.public, request).await.status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn sms_surveys_follow_the_answers(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let r = app
        .public(
            "POST",
            "/v1/webhooks",
            Some(&company.owner),
            Some(
                json!({ "url": "https://hooks.example.com/stemic", "events": ["flow.completed"] }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let survey = json!({ "start": "q1", "nodes": {
        "q1": { "type": "menu", "text": "Did you like our service?", "save_as": "liked", "options": [
            { "label": "Yes", "next": "q2", "value": "yes" },
            { "label": "No", "next": "why", "value": "no" } ] },
        "q2": { "type": "input", "text": "Rate us 1-5", "save_as": "rating", "kind": "rating", "next": "end" },
        "why": { "type": "input", "text": "What went wrong?", "save_as": "reason", "next": "end" },
        "end": { "type": "end", "text": "Thank you!" } } });
    let r = app
        .public(
            "POST",
            "/v1/flows",
            Some(&company.key),
            Some(json!({ "name": "Feedback", "kind": "survey", "definition": survey })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let flow_uri = format!("/v1/flows/{}", r.body["id"].as_str().unwrap());
    let send_survey = async |to: Vec<&str>, reply_to: &str| {
        app.public(
            "POST",
            &format!("{flow_uri}/send"),
            Some(&company.key),
            Some(json!({ "to": to, "reply_to": reply_to })),
        )
        .await
    };

    // Must be live, and replies must reach the company.
    assert_eq!(
        send_survey(vec!["+254712000001"], "+254711000001")
            .await
            .status,
        StatusCode::CONFLICT
    );
    app.public(
        "PATCH",
        &flow_uri,
        Some(&company.key),
        Some(json!({ "status": "live" })),
    )
    .await;
    assert_eq!(
        send_survey(vec!["+254712000001"], "+254711000001")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    app.as_owner(
        "POST",
        "/admin/inbound-numbers",
        Some(json!({ "number": "+254711000001", "kind": "longcode", "client_id": company.id })),
    )
    .await;

    let r = send_survey(vec!["+254712000001", "+254712000002"], "+254711000001").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["sessions"], 2);
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 98);
    let first: String = sqlx::query_scalar("SELECT body FROM batches")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(first, "Did you like our service?\n1. Yes\n2. No");
    // Already answering: not sent again.
    let r = send_survey(vec!["+254712000001"], "+254711000001").await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Replies move them along their own path.
    let reply = async |from: &str, text: &str, id: &str| {
        let r = inbound_sms(&app, DELIVERY_SECRET, "+254711000001", from, text, id).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    };
    let last_body = async |to: &str| -> String {
        sqlx::query_scalar(
            "SELECT b.body FROM messages m JOIN batches b ON b.id = m.batch_id
             WHERE m.recipient = $1 ORDER BY m.id DESC LIMIT 1",
        )
        .bind(to)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
    };
    reply("+254712000001", "1", "in-1").await;
    assert_eq!(last_body("+254712000001").await, "Rate us 1-5");
    reply("+254712000001", "great", "in-2").await;
    assert!(last_body("+254712000001")
        .await
        .starts_with("Please enter 1 to 5."));
    reply("+254712000001", "5", "in-3").await;
    assert_eq!(last_body("+254712000001").await, "Thank you!");
    reply("+254712000002", "2", "in-4").await;
    assert_eq!(last_body("+254712000002").await, "What went wrong?");
    reply("+254712000002", "Too slow", "in-5").await;
    // Finished: later texts are ordinary inbound messages again.
    reply("+254712000001", "hello", "in-6").await;
    assert_eq!(last_body("+254712000001").await, "Thank you!");

    let results = app
        .public(
            "GET",
            &format!("{flow_uri}/results"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(results.body["completed"], 2, "{:?}", results.body);
    assert_eq!(results.body["answers"]["liked"]["distinct_values"], 2);
    assert_eq!(
        results.body["answers"]["reason"]["top"][0]["value"],
        "Too slow"
    );
    assert_eq!(
        app.count("SELECT COUNT(*) FROM webhook_deliveries WHERE event = 'flow.completed'")
            .await,
        2
    );
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM webhook_deliveries WHERE event = 'flow.completed' ORDER BY id LIMIT 1",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(payload["answers"], json!({ "liked": "yes", "rating": "5" }));

    // Closing a survey abandons unanswered ones.
    send_survey(vec!["+254712000003"], "+254711000001").await;
    app.public(
        "PATCH",
        &flow_uri,
        Some(&company.key),
        Some(json!({ "status": "closed" })),
    )
    .await;
    assert_eq!(
        app.count("SELECT COUNT(*) FROM flow_sessions WHERE status = 'abandoned'")
            .await,
        1
    );
}

// ===========================================================================
// 32. Campaign approval
// ===========================================================================

#[sqlx::test]
async fn big_sends_wait_for_a_second_person(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    app.top_up(&company.id, "sms", 100).await;
    let (_, sender) = app.add_member(&company, "sender").await;
    let (_, admin) = app.add_member(&company, "admin").await;
    let three = ["+254712000001", "+254712000002", "+254712000003"];

    // Only approvers set the rule.
    let rule = json!({ "threshold": 3 });
    let r = app
        .public(
            "PUT",
            "/v1/account/approval-rule",
            Some(&sender),
            Some(rule.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .public(
            "PUT",
            "/v1/account/approval-rule",
            Some(&company.owner),
            Some(json!({ "threshold": 0 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "PUT",
            "/v1/account/approval-rule",
            Some(&company.owner),
            Some(rule),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // Small sends and approvers' own sends go straight out.
    let r = app.send_sms(&sender, &three[..2], "small").await;
    assert_eq!(r.body["status"], "queued");
    let r = app.send_sms(&admin, &three, "admin's own").await;
    assert_eq!(r.body["status"], "queued");

    // A sender's (or an API key's) big send is charged but held.
    let r = app.send_sms(&sender, &three, "Big sale!").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["status"], "pending_approval");
    let held = r.body["batch_id"].as_str().unwrap().to_string();
    let r = app.send_sms(&company.key, &three, "From software").await;
    assert_eq!(r.body["status"], "pending_approval");
    let from_key = r.body["batch_id"].as_str().unwrap().to_string();
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        100 - 2 - 3 - 3 - 3
    );
    assert_eq!(
        worker::run_once(&app.state, Channel::Sms).await.unwrap(),
        5,
        "held ones wait"
    );
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 0);

    let pending = app
        .public("GET", "/v1/approvals", Some(&sender), None)
        .await;
    assert_eq!(pending.body.as_array().unwrap().len(), 2);
    assert_eq!(pending.body[0]["body"], "Big sale!");
    assert!(pending.body[0]["submitted_by_email"].is_string());
    assert_eq!(
        app.count("SELECT COUNT(*) FROM notifications WHERE kind = 'approval_needed'")
            .await,
        2
    );

    // Senders can't approve.
    let approve = |id: &str| format!("/v1/batches/{id}/approve");
    let r = app
        .public("POST", &approve(&held), Some(&sender), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .public("POST", &approve(&held), Some(&admin), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["messages"], 3);
    let r = app
        .public("POST", &approve(&held), Some(&admin), None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "only once");
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 3);
    let status = app
        .public("GET", &format!("/v1/batches/{held}"), Some(&sender), None)
        .await;
    assert_eq!(
        (
            status.body["approval_status"].clone(),
            status.body["sent"].clone()
        ),
        (json!("approved"), json!(3))
    );

    // Rejecting needs a reason, cancels and refunds.
    let reject = format!("/v1/batches/{from_key}/reject");
    let r = app
        .public("POST", &reject, Some(&company.owner), Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "POST",
            &reject,
            Some(&company.owner),
            Some(json!({ "reason": "Wrong price" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["credits_refunded"], 3);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        100 - 2 - 3 - 3
    );
    let status = app
        .public(
            "GET",
            &format!("/v1/batches/{from_key}"),
            Some(&sender),
            None,
        )
        .await;
    assert_eq!(status.body["review_note"], "Wrong price");
    assert_eq!(status.body["cancelled"], 3);

    // Nobody approves their own send (e.g. one scheduled while they were
    // still a sender): pretend the admin submitted this one.
    let r = app.send_sms(&sender, &three, "Third").await;
    let third = r.body["batch_id"].as_str().unwrap().to_string();
    let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM client_users WHERE role = 'admin'")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    sqlx::query("UPDATE batches SET submitted_by_user = $2 WHERE id = $1::uuid")
        .bind(&third)
        .bind(admin_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    let r = app
        .public("POST", &approve(&third), Some(&admin), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The submitter may withdraw it; untouched ones expire after 7 days.
    let r = app
        .public(
            "POST",
            &format!("/v1/batches/{third}/cancel"),
            Some(&sender),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let status = app
        .public("GET", &format!("/v1/batches/{third}"), Some(&sender), None)
        .await;
    assert_eq!(status.body["approval_status"], "cancelled");
    let r = app.send_sms(&sender, &three, "Forgotten").await;
    let forgotten = r.body["batch_id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE batches SET created_at = now() - interval '8 days' WHERE id = $1::uuid")
        .bind(&forgotten)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        routes::approvals::expire_pending(&app.state).await.unwrap(),
        1
    );
    let status = app
        .public(
            "GET",
            &format!("/v1/batches/{forgotten}"),
            Some(&sender),
            None,
        )
        .await;
    assert_eq!(status.body["approval_status"], "rejected");
    assert_eq!(status.body["cancelled"], 3);

    // Turned off: everything goes straight out again.
    app.public(
        "PUT",
        "/v1/account/approval-rule",
        Some(&company.owner),
        Some(json!({ "threshold": null })),
    )
    .await;
    assert_eq!(
        app.send_sms(&sender, &three, "again").await.body["status"],
        "queued"
    );
}

// ===========================================================================
// 33. Premium-rate SMS
// ===========================================================================

async fn at_form(app: &TestApp, path: &str, fields: &[(&str, &str)]) -> Reply {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(sms_email_platform::providers::form_encode(
            fields,
        )))
        .unwrap();
    send(&app.public, request).await
}

#[sqlx::test]
async fn premium_services_charge_the_person_and_share_revenue(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    app.top_up(&company.id, "sms", 10).await;

    let service = |keyword: &str, kind: &str, price: i32| {
        json!({ "client_id": company.id, "name": format!("{keyword} service"), "number": "22555",
                "keyword": keyword, "kind": kind, "price_cents": price, "company_share_bp": 4000 })
    };
    for bad in [
        json!({ "client_id": company.id, "name": "x", "number": "+254700000000", "keyword": "NEWS",
                "kind": "on_demand", "price_cents": 1000, "company_share_bp": 4000 }),
        service("N", "on_demand", 1000),
        service("NEWS", "monthly", 1000),
        service("NEWS", "on_demand", 0),
    ] {
        let r = app
            .as_owner("POST", "/admin/premium-services", Some(bad.clone()))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = app
        .as_owner(
            "POST",
            "/admin/premium-services",
            Some(service("news", "on_demand", 1000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["keyword"], "NEWS");
    let on_demand = r.body["id"].as_str().unwrap().to_string();
    let r = app
        .as_owner(
            "POST",
            "/admin/premium-services",
            Some(service("NEWS", "on_demand", 1000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = app
        .as_owner(
            "POST",
            "/admin/premium-services",
            Some(service("DAILY", "subscription", 500)),
        )
        .await;
    let subscription = r.body["id"].as_str().unwrap().to_string();
    let mine = app
        .public("GET", "/v1/premium/services", Some(&company.key), None)
        .await;
    assert_eq!(mine.body.as_array().unwrap().len(), 2);
    let theirs = app
        .public("GET", "/v1/premium/services", Some(&other.key), None)
        .await;
    assert_eq!(theirs.body.as_array().unwrap().len(), 0);

    // On demand: someone texts NEWS; the company answers once (they pay).
    let inbound_path = format!("/webhooks/africastalking-inbound/{DELIVERY_SECRET}");
    let r = at_form(
        &app,
        &inbound_path,
        &[
            ("to", "22555"),
            ("from", "+254712000001"),
            ("text", "news today"),
            ("id", "P1"),
            ("linkId", "LINK-1"),
        ],
    )
    .await;
    assert_eq!(r.body["action"], "received", "{:?}", r.body);
    let inbound = app
        .public("GET", "/v1/inbound", Some(&company.key), None)
        .await;
    let inbound_id = inbound.body[0]["id"].as_i64().unwrap();
    let answer = json!({ "inbound_id": inbound_id, "message": "Today's headlines..." });
    let r = app
        .public(
            "POST",
            "/v1/premium/reply",
            Some(&other.key),
            Some(answer.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .public(
            "POST",
            "/v1/premium/reply",
            Some(&company.key),
            Some(answer.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["credits_charged"], 0);
    assert_eq!(
        app.balance(&company.id, Channel::Sms).await,
        10,
        "the company pays nothing"
    );
    let r = app
        .public(
            "POST",
            "/v1/premium/reply",
            Some(&company.key),
            Some(answer),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "one reply per text");
    let (link, sender): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT m.premium_link_id, b.sender_id FROM messages m JOIN batches b ON b.id = m.batch_id",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        (link.as_deref(), sender.as_deref()),
        (Some("LINK-1"), Some("22555"))
    );

    // An ordinary text can't get a premium reply.
    app.public(
        "POST",
        "/v1/keywords",
        Some(&company.owner),
        Some(json!({ "number": "22555", "keyword": "HELLO" })),
    )
    .await;
    at_form(
        &app,
        &inbound_path,
        &[
            ("to", "22555"),
            ("from", "+254712000009"),
            ("text", "hello"),
            ("id", "P2"),
        ],
    )
    .await;
    let inbound = app
        .public("GET", "/v1/inbound", Some(&company.key), None)
        .await;
    let plain_id = inbound.body[0]["id"].as_i64().unwrap();
    let r = app
        .public(
            "POST",
            "/v1/premium/reply",
            Some(&company.key),
            Some(json!({ "inbound_id": plain_id, "message": "hi" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.body);

    // Subscriptions come from the network.
    let sub_path = format!("/webhooks/africastalking-subscription/{DELIVERY_SECRET}");
    for (phone, update) in [
        ("+254712000001", "addition"),
        ("+254712000002", "addition"),
        ("+254712000002", "deletion"),
    ] {
        let r = at_form(
            &app,
            &sub_path,
            &[
                ("phoneNumber", phone),
                ("shortCode", "22555"),
                ("keyword", "daily"),
                ("updateType", update),
            ],
        )
        .await;
        assert_eq!(r.body["matched"], true, "{:?}", r.body);
    }
    let r = at_form(
        &app,
        "/webhooks/africastalking-subscription/guess",
        &[("phoneNumber", "+254712000003")],
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let subs = app
        .public(
            "GET",
            &format!("/v1/premium/services/{subscription}/subscribers"),
            Some(&company.key),
            None,
        )
        .await;
    assert_eq!(subs.body.as_array().unwrap().len(), 2);
    let broadcast = json!({ "message": "Your daily tip" });
    let r = app
        .public(
            "POST",
            &format!("/v1/premium/services/{on_demand}/send"),
            Some(&company.key),
            Some(broadcast.clone()),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "on-demand services don't broadcast"
    );
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let r = app
        .public(
            "POST",
            &format!("/v1/premium/services/{subscription}/send"),
            Some(&viewer),
            Some(broadcast.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .public(
            "POST",
            &format!("/v1/premium/services/{subscription}/send"),
            Some(&company.key),
            Some(broadcast),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.body);
    assert_eq!(r.body["messages"], 1, "cancelled subscribers are left out");

    // Sent through a provider that can do premium; revenue counts delivered ones.
    assert_eq!(worker::run_once(&app.state, Channel::Sms).await.unwrap(), 2);
    assert_eq!(
        app.count(
            "SELECT COUNT(*) FROM messages WHERE provider_message_id LIKE 'console-premium-%'"
        )
        .await,
        2
    );
    sqlx::query("UPDATE messages SET delivery_status = 'delivered'")
        .execute(&app.state.db)
        .await
        .unwrap();
    let revenue = app
        .public("GET", "/v1/premium/revenue", Some(&company.owner), None)
        .await;
    assert_eq!(revenue.status, StatusCode::OK, "{:?}", revenue.body);
    assert_eq!(revenue.body["gross_cents"], 1500);
    assert_eq!(revenue.body["company_share_cents"], 600);
    let all = app.as_owner("GET", "/admin/premium-revenue", None).await;
    assert_eq!(all.body["services"].as_array().unwrap().len(), 2);
    let r = app
        .as_owner("GET", "/admin/premium-revenue?month=2026-13", None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Switched off: no more sends; price changes don't rewrite the past.
    let r = app
        .as_owner(
            "PATCH",
            &format!("/admin/premium-services/{subscription}"),
            Some(json!({ "is_active": false, "price_cents": 900 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = app
        .public(
            "POST",
            &format!("/v1/premium/services/{subscription}/send"),
            Some(&company.key),
            Some(json!({ "message": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let revenue = app
        .public("GET", "/v1/premium/revenue", Some(&company.owner), None)
        .await;
    assert_eq!(revenue.body["gross_cents"], 1500);
}

// ===========================================================================
// 34. SMPP
// ===========================================================================

mod smpp_client {
    use sms_email_platform::smpp::pdu;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    pub struct Client {
        pub stream: TcpStream,
        sequence: u32,
    }

    impl Client {
        pub async fn connect(address: std::net::SocketAddr) -> Client {
            Client {
                stream: TcpStream::connect(address).await.unwrap(),
                sequence: 0,
            }
        }

        pub async fn send(&mut self, command: u32, body: &[u8]) -> u32 {
            self.sequence += 1;
            self.stream
                .write_all(&pdu::encode(command, 0, self.sequence, body))
                .await
                .unwrap();
            self.sequence
        }

        pub async fn answer(&mut self, command: u32, sequence: u32) {
            self.stream
                .write_all(&pdu::encode(command, 0, sequence, &[]))
                .await
                .unwrap();
        }

        /// The next PDU (None = connection closed). Fails the test after 10 s.
        pub async fn read(&mut self) -> Option<(pdu::Header, Vec<u8>)> {
            let read = async {
                let mut head = [0u8; 16];
                self.stream.read_exact(&mut head).await.ok()?;
                let header = pdu::Header::parse(&head);
                let mut body = vec![0u8; header.length as usize - 16];
                self.stream.read_exact(&mut body).await.ok()?;
                Some((header, body))
            };
            tokio::time::timeout(std::time::Duration::from_secs(10), read)
                .await
                .expect("no SMPP reply within 10 seconds")
        }

        /// Sends and returns the response's (status, body).
        pub async fn call(&mut self, command: u32, body: &[u8]) -> (u32, Vec<u8>) {
            let sequence = self.send(command, body).await;
            let (header, body) = self.read().await.expect("connection closed");
            assert_eq!(header.command_id, command | pdu::command::RESPONSE);
            assert_eq!(header.sequence, sequence);
            (header.status, body)
        }
    }

    pub fn bind(system_id: &str, password: &str) -> Vec<u8> {
        pdu::bind_body(&pdu::Bind {
            system_id: system_id.into(),
            password: password.into(),
            system_type: String::new(),
            interface_version: 0x34,
        })
    }

    pub fn submit(
        source: &str,
        destination: &str,
        message: &[u8],
        esm_class: u8,
        receipt: bool,
    ) -> Vec<u8> {
        pdu::submit_body(
            &pdu::Submit {
                source_ton: 5,
                source: source.into(),
                dest_ton: 1,
                destination: destination.into(),
                esm_class,
                registered_delivery: u8::from(receipt),
                data_coding: 3,
                message: message.to_vec(),
            },
            &[],
        )
    }

    /// The C-string at the start of a response body (message_id / system_id).
    pub fn cstring(body: &[u8]) -> String {
        let end = body.iter().position(|b| *b == 0).unwrap_or(body.len());
        String::from_utf8_lossy(&body[..end]).into_owned()
    }
}

#[sqlx::test]
async fn smpp_clients_bind_submit_and_get_receipts(pool: PgPool) {
    use smpp_client::{bind, cstring, submit, Client};
    use sms_email_platform::smpp::pdu::{self, command, status};

    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;

    // Accounts are managed by people, not API keys; the password shows once.
    let r = app
        .public(
            "POST",
            "/v1/smpp-accounts",
            Some(&company.key),
            Some(json!({ "system_id": "acme1" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .public(
            "POST",
            "/v1/smpp-accounts",
            Some(&company.owner),
            Some(json!({ "system_id": "a b" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .public(
            "POST",
            "/v1/smpp-accounts",
            Some(&company.owner),
            Some(json!({ "system_id": "acme1" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let password = r.body["password"].as_str().unwrap().to_string();
    let account_id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(password.len(), 8);
    let list = app
        .public("GET", "/v1/smpp-accounts", Some(&company.owner), None)
        .await;
    assert!(!list.body.to_string().contains(&password));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(sms_email_platform::smpp::serve(
        listener,
        app.state.clone(),
        stop_rx,
    ));

    // Wrong password: refused and disconnected.
    let mut bad = Client::connect(address).await;
    let (st, _) = bad
        .call(command::BIND_TRANSCEIVER, &bind("acme1", "wrongpw1"))
        .await;
    assert_eq!(st, status::BIND_FAILED);
    assert!(bad.read().await.is_none(), "closed after a failed bind");
    // Submitting before binding isn't allowed.
    let mut early = Client::connect(address).await;
    let (st, _) = early
        .call(
            command::SUBMIT_SM,
            &submit("", "254712000001", b"hi", 0, false),
        )
        .await;
    assert_eq!(st, status::INCORRECT_BIND_STATUS);

    let mut c = Client::connect(address).await;
    let (st, body) = c
        .call(command::BIND_TRANSCEIVER, &bind("acme1", &password))
        .await;
    assert_eq!((st, cstring(&body)), (status::OK, "STEMIC".to_string()));
    let (st, _) = c
        .call(command::BIND_TRANSCEIVER, &bind("acme1", &password))
        .await;
    assert_eq!(st, status::ALREADY_BOUND);
    assert_eq!(c.call(command::ENQUIRE_LINK, &[]).await.0, status::OK);

    // No credits yet.
    let (st, _) = c
        .call(
            command::SUBMIT_SM,
            &submit("", "254712000001", b"Hello", 0, true),
        )
        .await;
    assert_eq!(st, status::SUBMIT_FAILED);
    app.top_up(&company.id, "sms", 10).await;
    let (st, body) = c
        .call(
            command::SUBMIT_SM,
            &submit("", "254712000001", b"Hello", 0, true),
        )
        .await;
    assert_eq!(st, status::OK);
    let message_id: i64 = cstring(&body).parse().expect("numeric message id");
    assert_eq!(app.balance(&company.id, Channel::Sms).await, 9);
    let (recipient, account): (String, Option<Uuid>) =
        sqlx::query_as("SELECT recipient, smpp_account_id FROM messages WHERE id = $1")
            .bind(message_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(recipient, "+254712000001");
    assert_eq!(account.map(|a| a.to_string()), Some(account_id.clone()));

    // Bad sender and bad destination.
    let (st, _) = c
        .call(
            command::SUBMIT_SM,
            &submit("NOTMINE", "254712000001", b"x", 0, false),
        )
        .await;
    assert_eq!(st, status::INVALID_SOURCE);
    let (st, _) = c
        .call(command::SUBMIT_SM, &submit("", "abc", b"x", 0, false))
        .await;
    assert_eq!(st, status::INVALID_DESTINATION);
    // data_sm isn't supported: answered with generic_nack.
    let sequence = c.send(0x0000_0103, &[]).await;
    let (header, _) = c.read().await.unwrap();
    assert_eq!(
        (header.command_id, header.status, header.sequence),
        (command::GENERIC_NACK, status::INVALID_COMMAND_ID, sequence)
    );

    // A long message in two UDH parts becomes one message.
    let part1 = [&[0x05u8, 0x00, 0x03, 0x07, 0x02, 0x01][..], b"Hello, "].concat();
    let part2 = [&[0x05u8, 0x00, 0x03, 0x07, 0x02, 0x02][..], b"world"].concat();
    let (st, first) = c
        .call(
            command::SUBMIT_SM,
            &submit("", "254712000002", &part1, 0x40, false),
        )
        .await;
    assert_eq!(st, status::OK);
    assert!(cstring(&first).starts_with("part-"));
    let (st, last) = c
        .call(
            command::SUBMIT_SM,
            &submit("", "254712000002", &part2, 0x40, false),
        )
        .await;
    assert_eq!(st, status::OK);
    let joined: String = sqlx::query_scalar(
        "SELECT b.body FROM messages m JOIN batches b ON b.id = m.batch_id WHERE m.id = $1",
    )
    .bind(cstring(&last).parse::<i64>().unwrap())
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(joined, "Hello, world");

    // Sent, then delivered: a receipt arrives as deliver_sm.
    worker::run_once(&app.state, Channel::Sms).await.unwrap();
    sqlx::query(
        "UPDATE messages SET delivery_status = 'delivered', delivered_at = now() WHERE id = $1",
    )
    .bind(message_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    let (header, body) = c.read().await.expect("a receipt");
    assert_eq!(header.command_id, command::DELIVER_SM);
    let receipt = pdu::parse_submit(&body).unwrap();
    assert_eq!(receipt.esm_class, 0x04);
    assert_eq!(receipt.source, "254712000001");
    let text = String::from_utf8(receipt.message).unwrap();
    assert!(text.starts_with(&format!("id:{message_id} ")), "{text}");
    assert!(text.contains("stat:DELIVRD"), "{text}");
    c.answer(command::DELIVER_SM | command::RESPONSE, header.sequence)
        .await;
    let mut acknowledged = false;
    for _ in 0..50 {
        if app
            .count("SELECT COUNT(*) FROM messages WHERE smpp_dlr_sent_at IS NOT NULL")
            .await
            == 1
        {
            acknowledged = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(acknowledged, "the acknowledged receipt is recorded");

    // Switching the account off ends new binds.
    let r = app
        .public(
            "PATCH",
            &format!("/v1/smpp-accounts/{account_id}"),
            Some(&company.owner),
            Some(json!({ "is_active": false })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let mut late = Client::connect(address).await;
    assert_eq!(
        late.call(command::BIND_TRANSMITTER, &bind("acme1", &password))
            .await
            .0,
        status::BIND_FAILED
    );

    assert_eq!(c.call(command::UNBIND, &[]).await.0, status::OK);
    assert!(c.read().await.is_none());
    stop_tx.send(true).unwrap();
    server.await.unwrap();
}

// ===========================================================================
// 35. Every endpoint: no credentials, no entry
// ===========================================================================

/// Every company endpoint (all but sign-up, login, health and provider
/// webhooks), generated from the route table. Keep it in step with
/// src/routes/mod.rs: a new endpoint missing here is a review question.
const COMPANY_ENDPOINTS: [(&str, &str); 111] = [
    ("GET", "/v1/account/notifications/unread"),
    ("POST", "/v1/account/notifications/read"),
    ("POST", "/v1/inbound/1/reply"),
        ("POST", "/v1/auth/logout"),
        ("POST", "/v1/auth/change-password"),
        ("GET", "/v1/me"),
        ("GET", "/v1/users"),
        ("POST", "/v1/users"),
        ("PATCH", "/v1/users/00000000-0000-0000-0000-000000000000"),
        ("GET", "/v1/api-keys"),
        ("POST", "/v1/api-keys"),
        ("DELETE", "/v1/api-keys/00000000-0000-0000-0000-000000000000"),
        ("GET", "/v1/account"),
        ("PUT", "/v1/account/alerts"),
        ("GET", "/v1/account/approval-rule"),
        ("PUT", "/v1/account/approval-rule"),
        ("GET", "/v1/approvals"),
        ("POST", "/v1/batches/00000000-0000-0000-0000-000000000000/approve"),
        ("POST", "/v1/batches/00000000-0000-0000-0000-000000000000/reject"),
        ("GET", "/v1/account/transactions"),
        ("GET", "/v1/account/notifications"),
        ("GET", "/v1/sender-ids"),
        ("POST", "/v1/sender-ids"),
        ("DELETE", "/v1/sender-ids/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/sender-ids/00000000-0000-0000-0000-000000000000/documents"),
        ("DELETE", "/v1/sender-ids/00000000-0000-0000-0000-000000000000/documents/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/sender-ids/00000000-0000-0000-0000-000000000000/submit"),
        ("POST", "/v1/sender-ids/00000000-0000-0000-0000-000000000000/default"),
        ("GET", "/v1/email-domains"),
        ("POST", "/v1/email-domains"),
        ("DELETE", "/v1/email-domains/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/email-domains/00000000-0000-0000-0000-000000000000/check"),
        ("GET", "/v1/inbound"),
        ("GET", "/v1/inbound-numbers"),
        ("GET", "/v1/keywords"),
        ("POST", "/v1/keywords"),
        ("DELETE", "/v1/keywords/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/otp/send"),
        ("POST", "/v1/otp/verify"),
        ("GET", "/v1/smpp-accounts"),
        ("POST", "/v1/smpp-accounts"),
        ("PATCH", "/v1/smpp-accounts/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/smpp-accounts/00000000-0000-0000-0000-000000000000/reset-password"),
        ("GET", "/v1/premium/services"),
        ("GET", "/v1/premium/services/00000000-0000-0000-0000-000000000000/subscribers"),
        ("POST", "/v1/premium/services/00000000-0000-0000-0000-000000000000/send"),
        ("POST", "/v1/premium/reply"),
        ("GET", "/v1/premium/revenue"),
        ("GET", "/v1/flows"),
        ("POST", "/v1/flows"),
        ("GET", "/v1/flows/00000000-0000-0000-0000-000000000000"),
        ("PATCH", "/v1/flows/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/v1/flows/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/flows/00000000-0000-0000-0000-000000000000/simulate"),
        ("POST", "/v1/flows/00000000-0000-0000-0000-000000000000/send"),
        ("GET", "/v1/flows/00000000-0000-0000-0000-000000000000/sessions"),
        ("GET", "/v1/flows/00000000-0000-0000-0000-000000000000/results"),
        ("GET", "/v1/ussd-codes"),
        ("POST", "/v1/ussd-codes/assign"),
        ("POST", "/v1/whatsapp"),
        ("GET", "/v1/whatsapp/templates"),
        ("POST", "/v1/whatsapp/templates"),
        ("POST", "/v1/whatsapp/templates/00000000-0000-0000-0000-000000000000/refresh"),
        ("GET", "/v1/invoices"),
        ("GET", "/v1/invoices/00000000-0000-0000-0000-000000000000"),
        ("GET", "/v1/pricing"),
        ("GET", "/v1/pricing/quote"),
        ("POST", "/v1/sms"),
        ("POST", "/v1/email"),
        ("POST", "/v1/send"),
        ("GET", "/v1/batches/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/batches/00000000-0000-0000-0000-000000000000/cancel"),
        ("POST", "/v1/batches/00000000-0000-0000-0000-000000000000/retry-failed"),
        ("GET", "/v1/messages"),
        ("GET", "/v1/messages/export"),
        ("GET", "/v1/schedules"),
        ("GET", "/v1/schedules/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/v1/schedules/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/schedules/00000000-0000-0000-0000-000000000000/pause"),
        ("POST", "/v1/schedules/00000000-0000-0000-0000-000000000000/resume"),
        ("GET", "/v1/contacts"),
        ("POST", "/v1/contacts"),
        ("POST", "/v1/contacts/import"),
        ("GET", "/v1/contacts/00000000-0000-0000-0000-000000000000"),
        ("PATCH", "/v1/contacts/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/v1/contacts/00000000-0000-0000-0000-000000000000"),
        ("GET", "/v1/groups"),
        ("POST", "/v1/groups"),
        ("PATCH", "/v1/groups/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/v1/groups/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/groups/00000000-0000-0000-0000-000000000000/members"),
        ("DELETE", "/v1/groups/00000000-0000-0000-0000-000000000000/members"),
        ("GET", "/v1/templates"),
        ("POST", "/v1/templates"),
        ("GET", "/v1/templates/00000000-0000-0000-0000-000000000000"),
        ("PATCH", "/v1/templates/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/v1/templates/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/templates/00000000-0000-0000-0000-000000000000/preview"),
        ("GET", "/v1/stats/summary"),
        ("GET", "/v1/stats/daily"),
        ("GET", "/v1/webhooks"),
        ("POST", "/v1/webhooks"),
        ("DELETE", "/v1/webhooks/00000000-0000-0000-0000-000000000000"),
        ("POST", "/v1/webhooks/00000000-0000-0000-0000-000000000000/test"),
        ("GET", "/v1/webhooks/00000000-0000-0000-0000-000000000000/deliveries"),
        ("POST", "/v1/topups/mpesa"),
        ("GET", "/v1/topups/mpesa"),
        ("GET", "/v1/topups/mpesa/00000000-0000-0000-0000-000000000000"),
        ("GET", "/v1/topups/paybill"),
        ("POST", "/v1/topups/card"),
        ("GET", "/v1/topups/card/00000000-0000-0000-0000-000000000000"),
];

/// Every staff endpoint except login and health.
const STAFF_ENDPOINTS: [(&str, &str); 53] = [
    ("GET", "/admin/messages"),
        ("POST", "/admin/auth/logout"),
        ("POST", "/admin/auth/change-password"),
        ("GET", "/admin/me"),
        ("POST", "/admin/auth/2fa/setup"),
        ("POST", "/admin/auth/2fa/confirm"),
        ("GET", "/admin/staff"),
        ("POST", "/admin/staff"),
        ("PATCH", "/admin/staff/00000000-0000-0000-0000-000000000000"),
        ("PUT", "/admin/staff/00000000-0000-0000-0000-000000000000/clients/00000000-0000-0000-0000-000000000000"),
        ("DELETE", "/admin/staff/00000000-0000-0000-0000-000000000000/clients/00000000-0000-0000-0000-000000000000"),
        ("GET", "/admin/audit-log"),
        ("GET", "/admin/stats/overview"),
        ("GET", "/admin/suppressions"),
        ("DELETE", "/admin/suppressions/sms/x"),
        ("GET", "/admin/sender-ids"),
        ("GET", "/admin/sender-ids/00000000-0000-0000-0000-000000000000"),
        ("GET", "/admin/sender-ids/00000000-0000-0000-0000-000000000000/documents/00000000-0000-0000-0000-000000000000"),
        ("POST", "/admin/sender-ids/00000000-0000-0000-0000-000000000000/networks/safaricom"),
        ("GET", "/admin/paybill"),
        ("POST", "/admin/paybill/register-urls"),
        ("POST", "/admin/paybill/00000000-0000-0000-0000-000000000000/assign"),
        ("POST", "/admin/paybill/00000000-0000-0000-0000-000000000000/approve"),
        ("POST", "/admin/paybill/00000000-0000-0000-0000-000000000000/returned"),
        ("GET", "/admin/card-payments"),
        ("POST", "/admin/providers/00000000-0000-0000-0000-000000000000/register-ipn"),
        ("GET", "/admin/inbound-numbers"),
        ("POST", "/admin/inbound-numbers"),
        ("GET", "/admin/premium-services"),
        ("POST", "/admin/premium-services"),
        ("PATCH", "/admin/premium-services/00000000-0000-0000-0000-000000000000"),
        ("GET", "/admin/premium-revenue"),
        ("GET", "/admin/ussd-codes"),
        ("POST", "/admin/ussd-codes"),
        ("PUT", "/admin/clients/00000000-0000-0000-0000-000000000000/billing"),
        ("GET", "/admin/invoices"),
        ("POST", "/admin/invoices/00000000-0000-0000-0000-000000000000/mark-paid"),
        ("POST", "/admin/invoices/00000000-0000-0000-0000-000000000000/void"),
        ("GET", "/admin/pricing"),
        ("PUT", "/admin/pricing/sms"),
        ("PUT", "/admin/clients/00000000-0000-0000-0000-000000000000/prices"),
        ("GET", "/admin/providers"),
        ("POST", "/admin/providers"),
        ("PATCH", "/admin/providers/00000000-0000-0000-0000-000000000000"),
        ("POST", "/admin/providers/00000000-0000-0000-0000-000000000000/test"),
        ("GET", "/admin/payments/review"),
        ("POST", "/admin/payments/00000000-0000-0000-0000-000000000000/resolve"),
        ("POST", "/admin/payments/00000000-0000-0000-0000-000000000000/approve"),
        ("POST", "/admin/clients"),
        ("GET", "/admin/clients"),
        ("GET", "/admin/clients/00000000-0000-0000-0000-000000000000"),
        ("PATCH", "/admin/clients/00000000-0000-0000-0000-000000000000"),
        ("POST", "/admin/clients/00000000-0000-0000-0000-000000000000/topups"),
];

#[sqlx::test]
async fn every_endpoint_requires_credentials(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    for (method, path) in COMPANY_ENDPOINTS {
        let body = (method != "GET" && method != "DELETE").then(|| json!({}));
        let r = app.public(method, path, None, body.clone()).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} without a token"
        );
        let r = app
            .public(method, path, Some("sk_live_not-a-real-key"), body.clone())
            .await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with a made-up token"
        );
        // A company token means nothing on the staff side, and vice versa.
        let r = app.admin(method, path, Some(&company.owner), body).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{method} {path} on the admin port"
        );
    }
    for (method, path) in STAFF_ENDPOINTS {
        let body = (method != "GET" && method != "DELETE").then(|| json!({}));
        let r = app.admin(method, path, None, body.clone()).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} without a token"
        );
        let r = app
            .admin(method, path, Some(&company.owner), body.clone())
            .await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with a company token"
        );
        let r = app.public(method, path, Some(&app.owner), body).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{method} {path} on the public port"
        );
    }
}

// ===========================================================================
// 36. The endpoints not covered elsewhere
// ===========================================================================

#[sqlx::test]
async fn remaining_endpoints_work(pool: PgPool) {
    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;

    // GET /v1/account/approval-rule: off by default, readable by anyone in the company.
    let (_, viewer) = app.add_member(&company, "viewer").await;
    let r = app
        .public("GET", "/v1/account/approval-rule", Some(&viewer), None)
        .await;
    assert_eq!(
        (r.status, r.body.clone()),
        (StatusCode::OK, json!({ "threshold": null }))
    );

    // PATCH /v1/groups/{id}
    let r = app
        .public(
            "POST",
            "/v1/groups",
            Some(&company.key),
            Some(json!({ "name": "VIP" })),
        )
        .await;
    let group = r.body["id"].as_str().unwrap().to_string();
    let rename = json!({ "name": "VIP customers", "description": "Spent over KES 10,000" });
    let r = app
        .public(
            "PATCH",
            &format!("/v1/groups/{group}"),
            Some(&other.key),
            Some(rename.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "not theirs");
    let r = app
        .public(
            "PATCH",
            &format!("/v1/groups/{group}"),
            Some(&company.key),
            Some(rename),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let groups = app
        .public("GET", "/v1/groups", Some(&company.key), None)
        .await;
    assert_eq!(groups.body[0]["name"], "VIP customers");
    assert_eq!(groups.body[0]["description"], "Spent over KES 10,000");

    // DELETE /v1/webhooks/{id}
    let r = app
        .public(
            "POST",
            "/v1/webhooks",
            Some(&company.owner),
            Some(json!({ "url": "https://hooks.example.com/x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let endpoint = r.body["id"].as_str().unwrap().to_string();
    let r = app
        .public(
            "DELETE",
            &format!("/v1/webhooks/{endpoint}"),
            Some(&other.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .public(
            "DELETE",
            &format!("/v1/webhooks/{endpoint}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert!(r.status.is_success(), "{:?}", r.body);
    let list = app
        .public("GET", "/v1/webhooks", Some(&company.owner), None)
        .await;
    assert_eq!(
        list.body.as_array().map(Vec::len).unwrap_or(0),
        0,
        "{:?}",
        list.body
    );

    // DELETE /v1/keywords/{id}: switched off and the word freed for others.
    app.as_owner(
        "POST",
        "/admin/inbound-numbers",
        Some(json!({ "number": "22384", "kind": "shortcode" })),
    )
    .await;
    let claim = json!({ "number": "22384", "keyword": "ACME" });
    let r = app
        .public(
            "POST",
            "/v1/keywords",
            Some(&company.owner),
            Some(claim.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let keywords = app
        .public("GET", "/v1/keywords", Some(&company.owner), None)
        .await;
    let keyword = keywords.body[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        app.public(
            "POST",
            "/v1/keywords",
            Some(&other.owner),
            Some(claim.clone())
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    let r = app
        .public(
            "DELETE",
            &format!("/v1/keywords/{keyword}"),
            Some(&other.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .public(
            "DELETE",
            &format!("/v1/keywords/{keyword}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = app
        .public(
            "DELETE",
            &format!("/v1/keywords/{keyword}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "already gone");
    assert_eq!(
        app.public("POST", "/v1/keywords", Some(&other.owner), Some(claim))
            .await
            .status,
        StatusCode::CREATED,
        "the word is free again"
    );

    // GET /admin/inbound-numbers and GET /admin/ussd-codes
    let r = app.as_owner("GET", "/admin/inbound-numbers", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body[0]["number"], "22384");
    app.as_owner(
        "POST",
        "/admin/ussd-codes",
        Some(json!({ "code": "*384*1#", "client_id": company.id })),
    )
    .await;
    let r = app.as_owner("GET", "/admin/ussd-codes", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body[0]["code"], "*384*1#");
    assert_eq!(r.body[0]["client_id"], company.id.as_str());
    let (_, manager) = app.create_staff("account_manager").await;
    assert_eq!(
        app.admin("GET", "/admin/ussd-codes", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // GET /admin/pricing: defaults and tiers per channel.
    let r = app.as_owner("GET", "/admin/pricing", None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["sms"]["default_price_cents"], 80);
    assert!(r.body["whatsapp"].is_object(), "{:?}", r.body);
    assert_eq!(
        app.admin("GET", "/admin/pricing", Some(&manager), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // POST /admin/paybill/register-urls (owners only; simulated M-Pesa here).
    let r = app
        .as_owner("POST", "/admin/paybill/register-urls", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["registered"], true);
    let (_, sub_admin) = app.create_staff("sub_admin").await;
    assert_eq!(
        app.admin(
            "POST",
            "/admin/paybill/register-urls",
            Some(&sub_admin),
            None
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // DELETE /v1/sender-ids/{id}/documents/{doc_id}: only before submitting.
    let r = app
        .public(
            "POST",
            "/v1/sender-ids",
            Some(&company.owner),
            Some(
                json!({ "name": "ACMEKE", "purpose": "transactional", "networks": ["safaricom"],
                         "sample_message": "Your code is 123456" }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let sender = r.body["id"].as_str().unwrap().to_string();
    let doc = upload_doc(&app, &company.owner, &sender, "application/pdf", PDF).await;
    assert_eq!(doc.status, StatusCode::CREATED, "{:?}", doc.body);
    let doc_id = doc.body["id"].as_str().unwrap().to_string();
    let doc_path = format!("/v1/sender-ids/{sender}/documents/{doc_id}");
    assert_eq!(
        app.public("DELETE", &doc_path, Some(&other.owner), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r = app
        .public("DELETE", &doc_path, Some(&company.owner), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        app.public("DELETE", &doc_path, Some(&company.owner), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let doc = upload_doc(&app, &company.owner, &sender, "application/pdf", PDF).await;
    let doc_id = doc.body["id"].as_str().unwrap().to_string();
    let r = app
        .public(
            "POST",
            &format!("/v1/sender-ids/{sender}/submit"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let r = app
        .public(
            "DELETE",
            &format!("/v1/sender-ids/{sender}/documents/{doc_id}"),
            Some(&company.owner),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "locked once submitted");

    // POST /v1/smpp-accounts/{id}/reset-password: a new password, the old one stops working.
    let r = app
        .public(
            "POST",
            "/v1/smpp-accounts",
            Some(&company.owner),
            Some(json!({ "system_id": "acme9" })),
        )
        .await;
    let smpp = r.body["id"].as_str().unwrap().to_string();
    let old_hash: String = sqlx::query_scalar("SELECT password_hash FROM smpp_accounts")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let reset = format!("/v1/smpp-accounts/{smpp}/reset-password");
    assert_eq!(
        app.public("POST", &reset, Some(&other.owner), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.public("POST", &reset, Some(&company.key), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let r = app.public("POST", &reset, Some(&company.owner), None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["password"].as_str().unwrap().len(), 8);
    let new_hash: String = sqlx::query_scalar("SELECT password_hash FROM smpp_accounts")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_ne!(old_hash, new_hash);

    // DELETE /v1/flows/{id}: an unused draft goes away.
    let r = app
        .public(
            "POST",
            "/v1/flows",
            Some(&company.key),
            Some(json!({ "name": "Draft", "kind": "survey", "definition":
                { "start": "a", "nodes": { "a": { "type": "end", "text": "Thanks" } } } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let flow = format!("/v1/flows/{}", r.body["id"].as_str().unwrap());
    assert_eq!(
        app.public("DELETE", &flow, Some(&other.key), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.public("DELETE", &flow, Some(&company.key), None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.public("GET", &flow, Some(&company.key), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

// ===========================================================================
// 37. SMTP submission
// ===========================================================================

mod smtp_client {
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore};

    pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
    impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

    pub struct Client {
        conn: Option<BufReader<Box<dyn Io>>>,
    }

    /// The test CA the client trusts, and the server certificate it signed.
    pub const CA: &[u8] = include_bytes!("fixtures/smtp-test-ca.pem");
    pub const CERT: &[u8] = include_bytes!("fixtures/smtp-test-cert.pem");
    pub const KEY: &[u8] = include_bytes!("fixtures/smtp-test-key.pem");

    impl Client {
        pub async fn connect(address: std::net::SocketAddr) -> (Client, String) {
            let socket = TcpStream::connect(address).await.unwrap();
            let mut client = Client {
                conn: Some(BufReader::new(Box::new(socket))),
            };
            let greeting = client.read_reply().await;
            (client, greeting)
        }

        /// One whole reply (multi-line replies joined with \n).
        pub async fn read_reply(&mut self) -> String {
            let conn = self.conn.as_mut().unwrap();
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                let read = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    conn.read_line(&mut line),
                )
                .await
                .expect("no SMTP reply within 10 seconds")
                .unwrap();
                if read == 0 {
                    return lines.join("\n");
                }
                let line = line.trim_end().to_string();
                let more = line.as_bytes().get(3) == Some(&b'-');
                lines.push(line);
                if !more {
                    return lines.join("\n");
                }
            }
        }

        pub async fn send_raw(&mut self, text: &str) {
            let conn = self.conn.as_mut().unwrap().get_mut();
            conn.write_all(text.as_bytes()).await.unwrap();
            conn.flush().await.unwrap();
        }

        pub async fn cmd(&mut self, line: &str) -> String {
            self.send_raw(&format!("{line}\r\n")).await;
            self.read_reply().await
        }

        pub async fn starttls(&mut self) {
            assert!(self.cmd("STARTTLS").await.starts_with("220"));
            let plain = self.conn.take().unwrap().into_inner();
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from_pem_slice(CA).unwrap())
                .unwrap();
            let config = ClientConfig::builder_with_provider(Arc::new(
                tokio_rustls::rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(ServerName::try_from("localhost").unwrap(), plain)
                .await
                .unwrap();
            self.conn = Some(BufReader::new(Box::new(tls)));
        }
    }

    pub fn plain_auth(key: &str) -> String {
        use base64::Engine;
        let raw = format!("\0apikey\0{key}");
        format!(
            "AUTH PLAIN {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }
}

#[sqlx::test]
async fn smtp_submission_sends_like_the_api(pool: PgPool) {
    use smtp_client::{plain_auth, Client, CERT, KEY};
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let app = TestApp::new(pool).await;
    let company = app.create_company("Acme").await;
    let other = app.create_company("Other").await;
    // Acme has a verified sending domain.
    sqlx::query("INSERT INTO email_domains (client_id, domain, status) VALUES ($1::uuid, 'acme.co.ke', 'verified')")
        .bind(&company.id)
        .execute(&app.state.db)
        .await
        .unwrap();
    // A key that can't send email.
    let r = app
        .public(
            "POST",
            "/v1/api-keys",
            Some(&company.owner),
            Some(json!({ "name": "reader", "scopes": ["account:read"] })),
        )
        .await;
    let reader_key = r.body["api_key"].as_str().unwrap().to_string();

    let tls = sms_email_platform::smtp::tls_config(
        vec![CertificateDer::from_pem_slice(CERT).unwrap()],
        PrivateKeyDer::from_pem_slice(KEY).unwrap(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(sms_email_platform::smtp::serve(
        listener,
        app.state.clone(),
        tls,
        sms_email_platform::smtp::Settings {
            hostname: "smtp.test".into(),
            max_message_bytes: 20_000,
        },
        stop_rx,
    ));

    let (mut c, greeting) = Client::connect(address).await;
    assert!(greeting.starts_with("220 smtp.test"), "{greeting}");
    let ehlo = c.cmd("EHLO client.test").await;
    assert!(
        ehlo.contains("STARTTLS") && !ehlo.contains("AUTH"),
        "no login offered before TLS: {ehlo}"
    );
    // Logging in or sending before TLS is refused.
    assert!(c.cmd(&plain_auth(&company.key)).await.starts_with("530"));
    assert!(c
        .cmd("MAIL FROM:<billing@acme.co.ke>")
        .await
        .starts_with("530"));

    c.starttls().await;
    assert!(
        c.cmd("MAIL FROM:<billing@acme.co.ke>")
            .await
            .starts_with("503"),
        "EHLO again after TLS"
    );
    let ehlo = c.cmd("EHLO client.test").await;
    assert!(
        ehlo.contains("AUTH PLAIN LOGIN") && ehlo.contains("SIZE 20000"),
        "{ehlo}"
    );
    assert!(
        c.cmd("MAIL FROM:<billing@acme.co.ke>")
            .await
            .starts_with("530"),
        "login first"
    );
    assert!(c.cmd(&plain_auth("sk_live_wrong")).await.starts_with("535"));
    assert!(
        c.cmd(&plain_auth(&reader_key)).await.starts_with("535"),
        "needs email:send"
    );
    assert!(c.cmd(&plain_auth(&company.key)).await.starts_with("235"));

    // No credits yet: a temporary failure, so the sender's software retries later.
    let message = concat!(
        "From: \"Acme Billing\" <billing@acme.co.ke>\r\n",
        "To: jane@example.com\r\n",
        "Subject: =?UTF-8?Q?Your_receipt?=\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/alternative; boundary=\"zz\"\r\n",
        "\r\n",
        "--zz\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nThanks for paying KES 500.\r\n",
        "..A line that started with a dot\r\n",
        "--zz\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Thanks for paying <b>KES 500</b>.</p>\r\n",
        "--zz--\r\n",
        ".\r\n",
    );
    let send_message = async |c: &mut Client, from: &str, to: &[&str], body: &str| -> String {
        assert!(c
            .cmd(&format!("MAIL FROM:<{from}>"))
            .await
            .starts_with("250"));
        for rcpt in to {
            assert!(c.cmd(&format!("RCPT TO:<{rcpt}>")).await.starts_with("250"));
        }
        assert!(c.cmd("DATA").await.starts_with("354"));
        c.send_raw(body).await;
        c.read_reply().await
    };
    let r = send_message(
        &mut c,
        "billing@acme.co.ke",
        &["jane@example.com", "Jane@Example.com", "joe@example.com"],
        message,
    )
    .await;
    assert!(r.starts_with("452 4.3.1"), "{r}");

    app.top_up(&company.id, "email", 10).await;
    let r = send_message(
        &mut c,
        "billing@acme.co.ke",
        &["jane@example.com", "Jane@Example.com", "joe@example.com"],
        message,
    )
    .await;
    assert!(r.starts_with("250 2.0.0 Queued as "), "{r}");
    assert_eq!(
        app.balance(&company.id, Channel::Email).await,
        8,
        "two recipients (one repeated)"
    );
    let (from, subject, body, html): (Option<String>, Option<String>, String, Option<String>) =
        sqlx::query_as(
            "SELECT from_address, subject, body, body_html FROM batches WHERE channel = 'email'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(from.as_deref(), Some("billing@acme.co.ke"));
    assert_eq!(subject.as_deref(), Some("Your receipt"));
    assert_eq!(
        body,
        "Thanks for paying KES 500.\r\n.A line that started with a dot"
    );
    assert_eq!(
        html.as_deref(),
        Some("<p>Thanks for paying <b>KES 500</b>.</p>")
    );
    // Delivered by the normal email worker.
    assert_eq!(
        worker::run_once(&app.state, Channel::Email).await.unwrap(),
        2
    );

    // A From address on a domain that isn't theirs is refused.
    let spoof = message.replace("billing@acme.co.ke", "ceo@bank.example");
    let r = send_message(&mut c, "ceo@bank.example", &["jane@example.com"], &spoof).await;
    assert!(r.starts_with("550 5.7.1"), "{r}");
    // Attachments are refused, not silently dropped.
    let with_pdf = concat!(
        "From: billing@acme.co.ke\r\nSubject: Invoice\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n",
        "--b\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n",
        "--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=i.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n",
        "--b--\r\n.\r\n",
    );
    let r = send_message(
        &mut c,
        "billing@acme.co.ke",
        &["jane@example.com"],
        with_pdf,
    )
    .await;
    assert!(r.starts_with("554 5.6.1"), "{r}");
    // Too big.
    let huge = format!(
        "From: billing@acme.co.ke\r\nSubject: big\r\n\r\n{}\r\n.\r\n",
        vec!["x".repeat(990); 25].join("\r\n")
    );
    let r = send_message(&mut c, "billing@acme.co.ke", &["jane@example.com"], &huge).await;
    assert!(r.starts_with("552"), "{r}");
    // Bad recipients and commands out of order.
    assert!(c.cmd("RCPT TO:<jane@example.com>").await.starts_with("503"));
    assert!(c
        .cmd("MAIL FROM:<billing@acme.co.ke>")
        .await
        .starts_with("250"));
    assert!(c.cmd("RCPT TO:<not an address>").await.starts_with("501"));
    assert!(c.cmd("RSET").await.starts_with("250"));
    assert!(c.cmd("DATA").await.starts_with("503"));
    assert!(c.cmd("QUIT").await.starts_with("221"));

    // AUTH LOGIN works too; another company's key can't use Acme's domain.
    let (mut d, _) = Client::connect(address).await;
    d.cmd("EHLO client.test").await;
    d.starttls().await;
    d.cmd("EHLO client.test").await;
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    assert!(d.cmd("AUTH LOGIN").await.starts_with("334"));
    assert!(d.cmd(&b64("apikey")).await.starts_with("334"));
    assert!(d.cmd(&b64(&other.key)).await.starts_with("235"));
    app.top_up(&other.id, "email", 5).await;
    let r = send_message(&mut d, "billing@acme.co.ke", &["jane@example.com"], message).await;
    assert!(r.starts_with("550 5.7.1"), "{r}");

    // Text sent after STARTTLS but before the handshake: refused (injection).
    let (mut e, _) = Client::connect(address).await;
    e.cmd("EHLO x").await;
    e.send_raw("STARTTLS\r\nMAIL FROM:<billing@acme.co.ke>\r\n")
        .await;
    let r = e.read_reply().await;
    assert!(r.starts_with("554") || r.starts_with("220"), "{r}");

    stop_tx.send(true).unwrap();
    server.await.unwrap();
}
