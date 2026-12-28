pub mod automation;
pub mod library;
pub mod party;
pub mod playback;
pub mod system;
pub mod writes;

use crate::middleware;
use crate::state::AppState;
use axum::Router;
use std::sync::Arc;

pub fn build_router(state: Arc<AppState>) -> Router {
    let mut router: Router<Arc<AppState>> = Router::new()
        .merge(system::routes())
        .merge(library::routes())
        .merge(playback::routes())
        .merge(writes::routes())
        .merge(automation::routes())
        .merge(party::routes());
    if state.config.mock_enabled {
        router = router.merge(automation::dev_routes());
    }
    let guarded = router
        .fallback(system::pwa_fallback)
        .method_not_allowed_fallback(middleware::method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            middleware::guard,
        ))
        .with_state(Arc::clone(&state));
    let _ = state.self_router.set(guarded.clone());
    guarded
}
