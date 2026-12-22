//! Tauri 壳适配：把产品 `AppHandle` 接到共享桌面核心 `yixin_desktop`。

use tauri::{AppHandle, Emitter, Manager};
use yixin_desktop::{CoreState, DesktopHost};
use yixin_scope_app::{AppPaths, Product};

use crate::state::AppState;

pub(crate) use yixin_scope_app::flow_tag;

/// `AppHandle` 与共享核心的薄适配器（共享 crate 不依赖 tauri，无法直接给外部类型实现）。
#[derive(Clone)]
pub(crate) struct Host(pub(crate) AppHandle);

impl DesktopHost for Host {
    fn core(&self) -> &CoreState {
        self.0.state::<AppState>().inner().core()
    }

    fn emit_event<T: serde::Serialize + Clone>(&self, event: &str, payload: &T) {
        if let Err(e) = Emitter::emit(&self.0, event, payload.clone()) {
            tracing::warn!(error = %e, event, "事件广播失败");
        }
    }
}

pub fn init_tracing(paths: &AppPaths) {
    yixin_desktop::startup::init_tracing(paths, Product::Scope);
}

/// Tauri setup 阶段的公共启动逻辑：清理旧周期、补齐行情、拉起定时任务。
pub fn on_setup(app: &AppHandle, state: &AppState) {
    yixin_desktop::startup::on_setup(&Host(app.clone()), state.core());
}
