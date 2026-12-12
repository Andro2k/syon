//! El armazón de la ventana: una barra de estado arriba, con el botón que despliega la barra lateral y la miga de
//! pan; debajo, un riel de iconos a la izquierda y el contenido dentro de un marco. Cada destino tiene su vista.

use crate::i18n::t;
use crate::press::{pressable, pressable_block};
use crate::{
    app::{WINDOW_TITLE, confirm_exit},
    appearance,
    bridge::EngineBridge,
    models::UiState,
    router::Destination,
    status::StatusInfo,
    toasts::{Toast, ToastLevel},
    views::{
        chat::ChatView,
        commands::CommandsView,
        dashboard::DashboardView,
        music::MusicView,
        rewards::RewardsView,
        settings::{AppInfo, SettingsView},
        voice::VoiceView,
        widgets::WidgetsView,
    },
};
use gpui_kit::component::{
    ActiveTheme, Collapsible, Icon, IconName, StyledExt, TitleBar, WindowExt as _, h_flex,
    notification::{Notification, NotificationType},
    sidebar::{Sidebar, SidebarGroup, SidebarItem, SidebarMenuItem, SidebarToggleButton},
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::{
    App, Context, Decorations, ElementId, Entity, IntoElement, ParentElement, Render, SharedString,
    Styled, Subscription, Task, Window, div, prelude::*, px,
};
use std::rc::Rc;
use syon_app::UiSettings;
use syon_engine::PlatformCredentials;

/// Ancho de la barra lateral desplegada.
const SIDEBAR_WIDTH: f32 = 220.0;

/// Barra de título propia, para cuando el sistema no pone la suya (GNOME sobre Wayland). Su botón de cerrar pasa por
/// el mismo aviso que el cierre del sistema; sin `on_close_window` cerraría la ventana sin preguntar.
fn title_bar() -> TitleBar {
    TitleBar::new()
        .on_close_window(|_, window, cx| {
            confirm_exit(window, cx);
        })
        .child(div().text_sm().font_semibold().child(WINDOW_TITLE))
}

/// Icono de cada destino en la barra lateral.
const fn icon(destination: Destination) -> IconName {
    match destination {
        Destination::Dashboard => IconName::ChartPie,
        Destination::Chat => IconName::Inbox,
        Destination::Commands => IconName::SquareTerminal,
        Destination::Rewards => IconName::Heart,
        Destination::Music => IconName::Play,
        Destination::Voice => IconName::Mic,
        Destination::Widgets => IconName::LayoutDashboard,
        Destination::Settings => IconName::Settings,
    }
}

/// La notificación de GPUI Kit que dibuja `toast`: aparece arriba a la derecha (la posición por defecto de GPUI Kit),
/// con el icono y el color de su tono, y se cierra sola a los pocos segundos.
fn notification(toast: &Toast) -> Notification {
    let kind = match toast.level() {
        ToastLevel::Info => NotificationType::Info,
        ToastLevel::Success => NotificationType::Success,
        ToastLevel::Warning => NotificationType::Warning,
    };
    Notification::new()
        .with_type(kind)
        .title(toast.title())
        .message(toast.message())
}

/// Como `SidebarMenu`, pero cada elemento se hunde al pulsarlo.
#[derive(Clone)]
struct AnimatedMenu {
    items: Vec<SidebarMenuItem>,
    collapsed: bool,
}

impl AnimatedMenu {
    fn new(items: Vec<SidebarMenuItem>) -> Self {
        Self {
            items,
            collapsed: false,
        }
    }
}

impl Collapsible for AnimatedMenu {
    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    fn is_collapsed(&self) -> bool {
        self.collapsed
    }
}

impl SidebarItem for AnimatedMenu {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let id = id.into();
        let mut menu = v_flex().gap_2();
        for (index, item) in self.items.into_iter().enumerate() {
            let item_id = SharedString::from(format!("{id}-{index}"));
            let press_id = SharedString::from(format!("{id}-{index}-press"));
            let element = item.collapsed(self.collapsed).render(item_id, window, cx);
            menu = menu.child(pressable_block(press_id, element));
        }
        menu
    }
}

/// Lo que `app` entrega a la ventana: el puente con el engine y los modelos que dibujan las pantallas.
pub(crate) struct Wiring {
    /// Puente con el engine; mientras viva la ventana, vive el engine.
    pub(crate) bridge: Rc<EngineBridge>,
    /// Modelos de todas las pantallas.
    pub(crate) state: Entity<UiState>,
    /// Tarea que pasa los mensajes del puente a los modelos; soltarla la cancela.
    pub(crate) pump: Task<()>,
    /// Credenciales de la aplicación de cada plataforma.
    pub(crate) credentials: PlatformCredentials,
    /// Carpetas y versión de la aplicación, para la pantalla de ajustes.
    pub(crate) info: AppInfo,
}

/// Vista raíz: barra lateral y página.
pub(crate) struct Shell {
    destination: Destination,
    dashboard: Entity<DashboardView>,
    /// Barra lateral plegada a solo iconos; empieza así, como un riel.
    collapsed: bool,
    chat: Entity<ChatView>,
    commands: Entity<CommandsView>,
    rewards: Entity<RewardsView>,
    music: Entity<MusicView>,
    voice: Entity<VoiceView>,
    widgets: Entity<WidgetsView>,
    status: Entity<StatusInfo>,
    settings: Entity<SettingsView>,
    /// Los ajustes de la interfaz que ya se aplicaron (tema, idioma y segundo plano).
    applied_ui: UiSettings,
    _bridge: Rc<EngineBridge>,
    _pump: Task<()>,
    /// Observa los modelos para mostrar los avisos de eventos; soltarla deja de mostrarlos.
    _toasts: Subscription,
    /// Observa los modelos para aplicar los ajustes de la interfaz cuando cambian.
    _ui: Subscription,
}

impl Shell {
    pub(crate) fn new(wiring: Wiring, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Wiring {
            bridge,
            state,
            pump,
            credentials,
            info,
        } = wiring;
        let chat = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| ChatView::new(state, bridge, window, cx))
        };
        let commands = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| CommandsView::new(state, bridge, window, cx))
        };
        let rewards = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| RewardsView::new(state, bridge, window, cx))
        };
        let music = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| MusicView::new(state, bridge, window, cx))
        };
        let voice = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| VoiceView::new(state, bridge, window, cx))
        };
        let widgets = {
            let (state, bridge) = (state.clone(), Rc::clone(&bridge));
            cx.new(|cx| WidgetsView::new(state, bridge, cx))
        };
        // Los avisos de eventos (seguidor, suscripción, canje, directo) salen arriba a la derecha, sea cual sea la
        // pantalla abierta: por eso los muestra el armazón y no una vista.
        let toasts = cx.observe_in(&state, window, Self::show_toasts);
        let status = {
            let state = state.clone();
            cx.new(|cx| StatusInfo::new(state, cx))
        };
        // El tema, el idioma y el segundo plano se aplican cuando los ajustes de la interfaz cambian, vengan de la
        // pantalla de ajustes o de recargar `settings.toml`.
        let ui = cx.observe_in(&state, window, Self::apply_ui);
        let applied_ui = state.read(cx).settings.settings.ui.clone();
        let dashboard = {
            let state = state.clone();
            let shell = cx.weak_entity();
            cx.new(|cx| DashboardView::new(state, shell, cx))
        };
        let settings = {
            let bridge = Rc::clone(&bridge);
            cx.new(|cx| SettingsView::new(state, bridge, credentials, info, cx))
        };
        Self {
            destination: Destination::Dashboard,
            dashboard,
            collapsed: true,
            chat,
            commands,
            rewards,
            music,
            voice,
            widgets,
            status,
            _bridge: bridge,
            _pump: pump,
            settings,
            applied_ui,
            _toasts: toasts,
            _ui: ui,
        }
    }

    /// Aplica el tema, el idioma y el segundo plano cuando los ajustes de la interfaz cambian: solo entonces, no con cada
    /// cambio del modelo.
    fn apply_ui(&mut self, state: Entity<UiState>, window: &mut Window, cx: &mut Context<Self>) {
        let ui = state.read(cx).settings.settings.ui.clone();
        if ui != self.applied_ui {
            appearance::apply(&ui, Some(window), cx);
            self.applied_ui = ui;
        }
    }

    /// Recoge los avisos que dejó el modelo y los muestra como notificaciones de la ventana. Se llama cada vez que el
    /// modelo cambia; si no hay avisos, no hace nada.
    fn show_toasts(&mut self, state: Entity<UiState>, window: &mut Window, cx: &mut Context<Self>) {
        if state.read(cx).toasts.is_empty() {
            return;
        }
        let toasts = state.update(cx, |state, _| state.toasts.take());
        for toast in &toasts {
            window.push_notification(notification(toast), cx);
        }
    }

    pub(crate) fn select(&mut self, destination: Destination, cx: &mut Context<Self>) {
        self.destination = destination;
        cx.notify();
    }

    fn item(&self, destination: Destination, cx: &mut Context<Self>) -> SidebarMenuItem {
        SidebarMenuItem::new(destination.title())
            .icon(icon(destination))
            .active(self.destination == destination)
            .on_click(cx.listener(move |this, _, _, cx| this.select(destination, cx)))
    }

    fn group(
        &self,
        label: String,
        destinations: &[Destination],
        cx: &mut Context<Self>,
    ) -> SidebarGroup<AnimatedMenu> {
        let items: Vec<_> = destinations.iter().map(|d| self.item(*d, cx)).collect();
        SidebarGroup::new(label).child(AnimatedMenu::new(items))
    }

    fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let collapsed = self.collapsed;
        // Ajustes es un elemento de menú igual a los de arriba, con el mismo aspecto, la misma alineación a la izquierda y
        // la misma columna de iconos al plegar; solo va en el pie.
        let settings = AnimatedMenu::new(vec![self.item(Destination::Settings, cx)])
            .collapsed(collapsed)
            .render("settings-menu", window, cx)
            .into_any_element();
        Sidebar::new("syon-sidebar")
            .w(px(SIDEBAR_WIDTH))
            .collapsible(true)
            .collapsed(collapsed)
            .child(self.group(Destination::Chat.group(), &Destination::LIVE, cx))
            .child(self.group(Destination::Commands.group(), &Destination::CONTENT, cx))
            // Sin `SidebarFooter`: ese componente dibuja su propio recuadro con relleno y resalte, y deja el icono
            // descentrado respecto a los de arriba. El `Sidebar` ya da al pie el mismo relleno que a los grupos.
            .footer(div().w_full().child(settings))
    }

    /// Barra de estado de arriba: botón de plegar, divisor y miga de pan (SYON, el grupo y la pantalla).
    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, foreground) = (theme.muted_foreground, theme.border, theme.foreground);
        let destination = self.destination;
        let collapsed = self.collapsed;
        let separator = || Icon::new(IconName::ChevronRight).size_3().text_color(muted);
        StatusBar::new()
            // La barra va arriba: el filete separa por debajo, no por encima.
            .border_t_0()
            .border_b_1()
            .px_3()
            .py_2()
            .left(pressable(
                "press-sidebar-toggle",
                SidebarToggleButton::new()
                    .collapsed(collapsed)
                    .accessibility_label(if collapsed {
                        t!("shell-expand-sidebar")
                    } else {
                        t!("shell-collapse-sidebar")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapsed = !this.collapsed;
                        cx.notify();
                    })),
            ))
            .left(div().w(px(1.0)).h(px(16.0)).bg(border))
            .left(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .child(div().text_color(muted).child("SYON"))
                    .child(separator())
                    .child(div().text_color(muted).child(destination.group()))
                    .child(separator())
                    .child(div().text_color(foreground).child(destination.title())),
            )
            .right(self.status.clone())
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let content = match self.destination {
            Destination::Dashboard => div()
                .size_full()
                .child(self.dashboard.clone())
                .into_any_element(),
            Destination::Chat => div()
                .size_full()
                .child(self.chat.clone())
                .into_any_element(),
            Destination::Commands => div()
                .size_full()
                .child(self.commands.clone())
                .into_any_element(),
            Destination::Rewards => div()
                .size_full()
                .child(self.rewards.clone())
                .into_any_element(),
            Destination::Music => div()
                .size_full()
                .child(self.music.clone())
                .into_any_element(),
            Destination::Voice => div()
                .size_full()
                .child(self.voice.clone())
                .into_any_element(),
            Destination::Widgets => div()
                .size_full()
                .child(self.widgets.clone())
                .into_any_element(),
            Destination::Settings => div()
                .size_full()
                .child(self.settings.clone())
                .into_any_element(),
        };
        let body = h_flex().size_full().child(self.sidebar(window, cx)).child(
            v_flex().flex_1().min_w(px(0.0)).h_full().p_2().child(
                v_flex()
                    .size_full()
                    .border_1()
                    .border_color(border)
                    .rounded_lg()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h(px(0.0))
                            .when(self.destination != Destination::Settings, |this| {
                                this.pt_3()
                            })
                            .child(content),
                    ),
            ),
        );
        // Windows, macOS y los compositores con decoración de servidor ya dibujan su propia barra.
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        v_flex()
            .size_full()
            .when(client_decorated, |this| this.child(title_bar()))
            .child(self.status_bar(cx))
            .child(div().flex_1().min_h(px(0.0)).child(body))
    }
}
