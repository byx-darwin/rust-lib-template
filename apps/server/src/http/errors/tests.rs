use anyhow::Result;
use axum::body::to_bytes;
use laravel::config::Env;
use serde_json::Value;
use tower::ServiceExt;

use super::*;

#[tokio::test]
async fn test_should_preserve_auth_headers_and_publish_only_safe_errors() -> Result<()> {
    const PRIVATE: &str = "private backend diagnostic";
    const CHALLENGE: &str = "Bearer realm=\"example\"";
    let directory = tempfile::tempdir()?;
    let app = crate::app::configure(Env::from_iter([
        ("APP_BASE_PATH", directory.path().to_string_lossy().as_ref()),
        ("APP_ENV", "testing"),
        ("APP_URL", "http://localhost"),
    ]))?
    .with_routing(|routing, _| {
        routing.api(|routes| {
            routes.get("/authenticate", || async {
                Err::<(), _>(
                    laravel::abort_with(401, PRIVATE)
                        .with_header(header::WWW_AUTHENTICATE, CHALLENGE),
                )
            });
            routes.get("/resource", || async {
                Err::<(), _>(laravel::abort_with(404, PRIVATE))
            });
            routes.get("/internal", || async {
                Err::<(), _>(laravel::abort_with(500, PRIVATE))
            });
            routes.get("/unavailable", || async {
                Err::<(), _>(laravel::abort_with(503, PRIVATE))
            });
            routes.get("/conflict", || async {
                ApiError::from_status(StatusCode::CONFLICT).with_reason(
                    "ALREADY_EXISTS",
                    "Resource already exists",
                    6,
                )
            });
        });
    })
    .try_create()?;
    let router = crate::app::router(app);
    for (path, status, code, challenge) in [
        ("/api/authenticate", 401, "UNAUTHENTICATED", Some(CHALLENGE)),
        ("/api/resource", 404, "RESOURCE_NOT_FOUND", None),
        ("/api/conflict", 409, "ALREADY_EXISTS", None),
        ("/api/internal", 500, "INTERNAL_ERROR", None),
        ("/api/unavailable", 503, "SERVICE_UNAVAILABLE", None),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            challenge
        );
        let id = response
            .headers()
            .get(REQUEST_ID)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing request ID"))?;
        let body = to_bytes(response.into_body(), 1024).await?;
        assert!(!String::from_utf8_lossy(&body).contains(PRIVATE));
        let problem: Value = serde_json::from_slice(&body)?;
        assert_eq!(
            problem.get("status").and_then(Value::as_u64),
            Some(status.into())
        );
        assert_eq!(problem.get("code").and_then(Value::as_str), Some(code));
        assert_eq!(
            problem.get("requestId").and_then(Value::as_str),
            Some(id.to_str()?)
        );
    }
    Ok(())
}

#[derive(Debug)]
struct EarlyReject;

impl Middleware for EarlyReject {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: Next,
    ) -> laravel::Result<laravel::http::Response> {
        if request.uri().path() == "/api/early" {
            return Ok(
                laravel::http::Response::new("early rejection").with_status(StatusCode::FORBIDDEN)
            );
        }
        Ok(next.run(request).await)
    }
}

fn test_router() -> Result<Router> {
    let app = crate::app::configure(Env::from_iter([
        ("APP_ENV", "testing"),
        ("APP_URL", "http://localhost"),
    ]))?
    .with_middleware(|config, _| {
        config.prepend(EarlyReject);
    })
    .with_errors(|config, _| {
        config.render(|_: &std::fmt::Error, _, _| {
            Some(ApiError::from_status(StatusCode::NOT_FOUND).with_reason(
                "WIDGET_NOT_FOUND",
                "Widget not found",
                5,
            ))
        });
        config.render(|_: &std::io::Error, _, _| Some(laravel::http::Redirect::to("/login")));
    })
    .with_routing(|routing, _| {
        routing.api(|routes| {
            routes.get("/direct-404", || async { StatusCode::NOT_FOUND });
            routes.get("/typed-404", || async {
                laravel::Error::new(404, std::fmt::Error)
            });
            routes.get("/other-id", || async {
                laravel::abort(404).with_header(REQUEST_ID, "downstream-id")
            });
            routes.get("/range", || async {
                (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, "bytes */1234")],
                )
            });
            routes.get("/login-redirect", || async {
                laravel::Error::new(401, std::io::Error::other("login needed"))
            });
            routes.get("/login-challenge", || async {
                laravel::Error::new(401, std::io::Error::other("login needed"))
                    .with_header(header::WWW_AUTHENTICATE, "Bearer")
            });
            routes.get("/success-with-id", || async {
                laravel::http::Response::new("ok").with_header(REQUEST_ID, "downstream-id")
            });
        });
    })
    .try_create()?;
    Ok(crate::app::router(app))
}

async fn get(router: Router, path: &str) -> Result<Response> {
    Ok(router
        .oneshot(
            Request::builder()
                .uri(path)
                .header(header::HOST, "localhost")
                .body(Body::empty())?,
        )
        .await?)
}

#[tokio::test]
async fn test_should_render_early_errors_and_distinguish_not_found() -> Result<()> {
    let router = test_router()?;
    for (path, code) in [
        ("/api/early", "PERMISSION_DENIED"),
        ("/api/missing", "ROUTE_NOT_FOUND"),
        ("/api/direct-404", "RESOURCE_NOT_FOUND"),
        ("/api/typed-404", "WIDGET_NOT_FOUND"),
    ] {
        let response = get(router.clone(), path).await?;
        let raw = to_bytes(response.into_body(), 1024).await?;
        let body: Value = serde_json::from_slice(&raw)?;
        assert_eq!(body.get("code").and_then(Value::as_str), Some(code));
    }
    Ok(())
}

#[tokio::test]
async fn test_should_use_the_canonical_id_and_keep_range_metadata() -> Result<()> {
    let router = test_router()?;
    let response = get(router.clone(), "/api/other-id").await?;
    let id = response
        .headers()
        .get(REQUEST_ID)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing request ID"))?;
    assert_ne!(id, "downstream-id");
    let raw = to_bytes(response.into_body(), 1024).await?;
    let body: Value = serde_json::from_slice(&raw)?;
    assert_eq!(
        body.get("requestId").and_then(Value::as_str),
        Some(id.to_str()?)
    );

    let success = get(router.clone(), "/api/success-with-id").await?;
    assert_eq!(success.status(), 200);
    let success_id = success
        .headers()
        .get(REQUEST_ID)
        .ok_or_else(|| anyhow::anyhow!("missing success request ID"))?;
    assert_ne!(success_id, "downstream-id");
    assert_ne!(success_id, &id);

    let range = get(router, "/api/range").await?;
    assert_eq!(range.status(), 416);
    assert_eq!(
        range
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok()),
        Some("bytes */1234")
    );
    Ok(())
}

#[tokio::test]
async fn test_should_require_a_challenge_to_convert_a_login_redirect() -> Result<()> {
    let router = test_router()?;
    let response = get(router.clone(), "/api/login-redirect").await?;
    assert!(response.status().is_redirection());
    assert!(response.headers().contains_key(header::LOCATION));

    let response = get(router, "/api/login-challenge").await?;
    assert_eq!(response.status(), 401);
    assert_eq!(
        response
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer"),
    );
    assert!(!response.headers().contains_key(header::LOCATION));
    Ok(())
}
