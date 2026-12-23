// Keep the handler registration and the authorization test inventory in sync.
macro_rules! define_rest_routes {
    ($($path:literal => $first:ident($handler:ident) $(.$method:ident($next:ident))*),* $(,)?) => {
        fn rest_router() -> axum::Router<crate::AppState> {
            axum::Router::new()
                $(.route($path, $first($handler)$(.$method($next))*))*
        }

        #[cfg(test)]
        pub(crate) const REST_METHODS: &[(&str, &str)] = &[
            $((stringify!($first), $path), $((stringify!($method), $path),)*)*
        ];
    };
}

pub(crate) mod auth;
pub(crate) mod db_api;
pub(crate) mod home;
pub(crate) mod impersonation;
pub(crate) mod invite;

use crate::error::{AppError, AppResult};

pub(crate) fn render(template: impl askama::Template) -> AppResult<axum::response::Html<String>> {
    template
        .render()
        .map(axum::response::Html)
        .map_err(AppError::internal)
}
