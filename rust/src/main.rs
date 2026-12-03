pub mod controllers;
pub mod models;
pub mod services;

use std::process::ExitCode;

use laravel::foundation::Application;
use laravel::routing::Router;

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
