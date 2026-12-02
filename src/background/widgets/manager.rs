use std::sync::LazyLock;

use seelen_core::{
    resource::WidgetId,
    state::{WidgetLoader, WidgetStatus},
    system_state::PowerMode,
};

use crate::{
    error::{Result, ResultLogExt},
    resources::RESOURCES,
    state::FULL_STATE,
    system_modules::{
        monitors::MonitorManager,
        power::{PowerEvent, PowerManager},
    },
    utils::lock_free::SyncHashMap,
    widgets::{WidgetWebviewLabel, loader::WidgetDeployment},
};

pub static WIDGET_MANAGER: LazyLock<WidgetManager> = LazyLock::new(WidgetManager::create);

pub struct WidgetManager {
    /// group of widgets instances by widget resource id
    pub deployments: SyncHashMap<WidgetId, WidgetDeployment>,
}

impl WidgetManager {
    fn create() -> Self {
        let sub_id = MonitorManager::subscribe(|_event| {
            WIDGET_MANAGER.reconcile().log_error();
        });
        MonitorManager::set_event_handler_priority(&sub_id, 1);

        PowerManager::subscribe(|event| {
            if let PowerEvent::ModeChanged { mode } = event
                && FULL_STATE.load().settings.suspend_on_game_mode
            {
                match mode {
                    PowerMode::GameMode => WIDGET_MANAGER.suspend_all(),
                    _ => WIDGET_MANAGER.resume_all().log_error(),
                }
            }
        });
        // events are only emitted once the manager exists
        PowerManager::instance();

        Self {
            deployments: SyncHashMap::new(),
        }
    }

    pub fn is_ready(&self, label: &WidgetWebviewLabel) -> bool {
        self.deployments
            .get(&label.widget_id, |deploy| {
                deploy.pods.any(|(key, pod)| key == label && pod.is_ready())
            })
            .unwrap_or(false)
    }

    pub fn set_status(&self, label: &WidgetWebviewLabel, status: WidgetStatus) {
        self.deployments.get(&label.widget_id, |deploy| {
            deploy.pods.get(label, |instance| {
                instance.set_status(status);
            });
        });
    }

    /// Game mode frees the widgets nobody is looking at. The shell (toolbar, dock,
    /// wallpaper, warm popups) is never torn down: game mode is system wide, so
    /// destroying it blanked every monitor, not only the one with the game, and
    /// rebuilding it took over a second after leaving the game. Hiding the shell
    /// under a fullscreen window is done per monitor by the widgets themselves.
    pub fn suspend_all(&self) {
        self.deployments.for_each(|(_, deploy)| {
            if deploy.definition.lazy {
                deploy.pods.retain(|(_, pod)| pod.is_visible());
            }
        });
    }

    pub fn resume_all(&self) -> Result<()> {
        self.reconcile()
    }

    pub fn reconcile(&self) -> Result<()> {
        // remove deleted resources
        self.deployments
            .retain(|(key, _)| RESOURCES.widgets.contains_sync(key));

        let mut filtered = Vec::new();
        RESOURCES.widgets.iter_sync(|k, w| {
            if w.loader != WidgetLoader::Legacy {
                filtered.push((k.clone(), w.clone()));
            }
            true
        });

        let state = FULL_STATE.load();
        for (id, widget) in filtered {
            if !state.is_widget_enabled(&id) {
                self.deployments.remove(&id);
                continue;
            }

            if !self.deployments.contains_key(&id) {
                self.deployments
                    .upsert(id.clone(), WidgetDeployment::new(widget));
            }
        }

        // lazy creation of webviews to reduce startup time
        std::thread::spawn(|| {
            fn reconcile(deployment: &WidgetDeployment) {
                deployment.reconcile();
                if !deployment.definition.lazy {
                    deployment.start_all_webviews();
                }
            }

            // More visual widgets load first
            for priority in [
                WidgetId::known_wall(),
                WidgetId::known_toolbar(),
                WidgetId::known_weg(),
            ] {
                WIDGET_MANAGER.deployments.get(&priority, |deployment| {
                    reconcile(deployment);
                });
            }

            // All other widgets
            WIDGET_MANAGER.deployments.for_each(|(_, deployment)| {
                reconcile(deployment);
            });
        });

        Ok(())
    }
}
