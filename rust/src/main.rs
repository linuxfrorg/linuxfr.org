pub mod controllers;
pub mod models;
pub mod services;

use std::process::ExitCode;

use laravel::foundation::Application;
use laravel::http::{Middleware, Next, Request, Response, header};
use laravel::routing::Router;

struct Utf8HtmlCharset;

impl Middleware for Utf8HtmlCharset {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let mut response = next.run(request).await;
        if let Some(ct) = response.headers().get(header::CONTENT_TYPE)
            && ct.to_str().is_ok_and(|s| s.eq_ignore_ascii_case("text/html"))
        {
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("text/html; charset=utf-8"),
            );
        }
        Ok(response)
    }
}

fn web(route: &mut Router) {
    controllers::public::register_routes(route);
    controllers::community::register_routes(route);
    controllers::accounts::register_routes(route);
    controllers::redaction::register_routes(route);
    controllers::moderation::register_routes(route);
    controllers::admin::register_routes(route);
    controllers::api::register_routes(route);
    controllers::public::register_static_fallback(route);
}

fn main() -> ExitCode {
    Application::configure()
        .with_middleware(|middleware, _| {
            middleware.append(Utf8HtmlCharset);
        })
        .with_views(|views, _| {
            services::view_helpers::register_view_helpers(views);
        })
        .with_routing(|routing, _| {
            routing.health("/up");
            routing.web(web);
            routing.routes(controllers::api::register_stateless_routes);
        })
        .run()
}
