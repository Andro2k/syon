//! Pantalla de Música (diseño 011 y diseño 016): lo que suena con pausa, salto y volumen, pedir una pista, la cola y las
//! playlists.
//!
//! La vista solo manda órdenes al puente y dibuja los modelos: el engine decide qué entra en la cola, valida los nombres
//! de las playlists y guarda todo. Lo que suena, la cola y el volumen llegan por el hilo de estado del puente (cada
//! 250 ms); las playlists y el aviso de la última orden, cuando el puente termina de leerlas o de ejecutarla.

use crate::i18n::t;
use crate::press::pressable;
use crate::{
    bridge::EngineBridge,
    models::{MusicModel, PlaylistContents, UiState},
};
use gpui_kit::assets::IconName as CatalogIcon;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    progress::Progress,
    slider::{Slider, SliderEvent, SliderState},
    tag::Tag,
    v_flex,
};
use gpui_kit::{
    App, Context, Div, Entity, IntoElement, ObjectFit, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div, img, prelude::*, px,
};
use std::{io, path::Path, rc::Rc, time::Duration};
use syon_app::{QueueEntry, Track, VideoId};

/// Pistas de la cola de las que se pide la carátula.
const QUEUE_COVERS: usize = 10;
/// Pistas de la cola que se muestran en «a continuación».
const UP_NEXT: usize = 3;

/// Una duración como `m:ss`, o `h:mm:ss` si pasa de una hora.
fn clock(duration: Duration) -> String {
    let total = duration.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Quién pidió la pista: el nombre en el chat o, si la puso el streamer, esa palabra.
fn requested_by(entry: &QueueEntry) -> String {
    entry
        .requester
        .as_ref()
        .map_or_else(|| t!("music-streamer"), |requester| requester.name.clone())
}

/// Marco común de las tarjetas.
fn card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w(px(0.0))
        .gap_2()
        .p_3()
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius)
}

/// Vista de la pantalla de música.
pub(crate) struct MusicView {
    state: Entity<UiState>,
    bridge: Rc<EngineBridge>,
    request: Entity<InputState>,
    new_playlist: Entity<InputState>,
    add_track: Entity<InputState>,
    volume: Entity<SliderState>,
    /// Volumen que la persona acaba de soltar y el engine aún no confirmó: mientras tanto el control no vuelve atrás.
    pending_volume: Option<u8>,
    /// Por qué no se pudo lanzar la última orden (el hilo no arrancó).
    launch_error: Option<String>,
    /// La pista que sonaba cuando se pidieron por última vez las recientes y el ranking (`None` si aún no se pidieron):
    /// cuando cambia, vuelven a pedirse.
    last_track: Option<Option<VideoId>>,
    _observe: Subscription,
    _volume_events: Subscription,
}

impl MusicView {
    pub(crate) fn new(
        state: Entity<UiState>,
        bridge: Rc<EngineBridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let request =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("music-request-hint")));
        let new_playlist =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("music-playlist-name-hint")));
        let add_track =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("music-playlist-add-hint")));
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(0.0)
        });
        let observe = cx.observe_in(&state, window, |this, state, window, cx| {
            this.sync_volume(state.read(cx).music.volume, window, cx);
            this.refresh_history(cx);
            this.request_covers(cx);
            cx.notify();
        });
        let volume_events = cx.subscribe(&volume, |this, _, event: &SliderEvent, cx| {
            if let SliderEvent::Release(value) = event {
                let volume = value.end().round().clamp(0.0, 100.0) as u8;
                this.pending_volume = Some(volume);
                let result = this.bridge.music_set_volume(volume);
                this.note(result);
                cx.notify();
            }
        });
        let mut view = Self {
            state,
            bridge,
            request,
            new_playlist,
            add_track,
            volume,
            pending_volume: None,
            launch_error: None,
            last_track: None,
            _observe: observe,
            _volume_events: volume_events,
        };
        let result = view.bridge.load_music_library(None);
        view.note(result);
        view.refresh_history(cx);
        let current = view.state.read(cx).music.volume;
        view.sync_volume(current, window, cx);
        view
    }

    /// Guarda el motivo si la orden no se pudo lanzar; si salió, borra el anterior.
    fn note(&mut self, result: io::Result<()>) {
        self.launch_error = result
            .err()
            .map(|error| t!("music-launch-failed", error = error.to_string()));
    }

    /// Pone el control de volumen en el que dice el engine, salvo que la persona acabe de cambiarlo.
    fn sync_volume(&mut self, volume: u8, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_volume {
            if pending != volume {
                return;
            }
            self.pending_volume = None;
        }
        let current = self.volume.read(cx).value().end().round() as i64;
        if current != i64::from(volume) {
            self.volume.update(cx, |slider, cx| {
                slider.set_value(f32::from(volume), window, cx)
            });
        }
    }

    /// Texto de un campo, sin espacios en los bordes.
    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// Vacía un campo.
    fn clear(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
        input.update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn submit_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = Self::text(&self.request, cx);
        if text.is_empty() {
            return;
        }
        let result = self.bridge.music_request(text);
        self.note(result);
        Self::clear(&self.request, window, cx);
        cx.notify();
    }

    fn submit_new_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = Self::text(&self.new_playlist, cx);
        if name.is_empty() {
            return;
        }
        let result = self.bridge.create_playlist(name);
        self.note(result);
        Self::clear(&self.new_playlist, window, cx);
        cx.notify();
    }

    fn submit_add_track(&mut self, playlist: String, window: &mut Window, cx: &mut Context<Self>) {
        let text = Self::text(&self.add_track, cx);
        if text.is_empty() {
            return;
        }
        let result = self.bridge.add_to_playlist(playlist, text);
        self.note(result);
        Self::clear(&self.add_track, window, cx);
        cx.notify();
    }

    fn confirm_delete(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (view, name_to_delete) = (view.clone(), name.clone());
            alert
                .title(t!("music-delete-title", name = name.as_str()))
                .description(t!("music-delete-description"))
                .confirm()
                .ok_text(t!("music-delete"))
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(t!("music-cancel"))
                .on_ok(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        let result = this.bridge.delete_playlist(name_to_delete.clone());
                        this.note(result);
                        cx.notify();
                    });
                    true
                })
        });
    }

    /// Vuelve a leer las pistas recientes y el ranking cuando cambia la pista que suena (y la primera vez).
    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        let current = self
            .state
            .read(cx)
            .music
            .now_playing
            .as_ref()
            .map(|playing| playing.entry.track.id.clone());
        if self.last_track.as_ref() == Some(&current) {
            return;
        }
        self.last_track = Some(current);
        if let Err(error) = self.bridge.load_music_history() {
            self.note(Err(error));
        }
    }

    /// Pide al engine las carátulas que se van a dibujar y aún no se han pedido.
    fn request_covers(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<Track> = {
            let model = self.state.read(cx);
            let mut wanted = Vec::new();
            if let Some(playing) = &model.music.now_playing {
                wanted.push(playing.entry.track.clone());
            }
            wanted.extend(
                model
                    .music
                    .queue
                    .iter()
                    .take(QUEUE_COVERS)
                    .map(|entry| entry.track.clone()),
            );
            wanted.extend(model.music_history.recent.iter().cloned());
            wanted.extend(model.music_history.top.iter().map(|top| top.track.clone()));
            wanted
        };
        let to_fetch = self
            .state
            .update(cx, |state, _| state.covers.request(wanted));
        if to_fetch.is_empty() {
            return;
        }
        if let Err(error) = self.bridge.fetch_covers(to_fetch) {
            self.note(Err(error));
        }
    }

    /// La carátula de `track` en un cuadrado de `size` píxeles, o un recuadro con una nota si aún no está.
    fn cover(&self, track: Option<&Track>, size: f32, cx: &App) -> Div {
        let theme = cx.theme();
        let frame = div()
            .size(px(size))
            .flex_none()
            .rounded_lg()
            .overflow_hidden()
            .bg(theme.muted);
        let path = track
            .and_then(|track| self.state.read(cx).covers.path(&track.id))
            .map(Path::to_path_buf);
        match path {
            Some(path) => frame.child(img(path).size_full().object_fit(ObjectFit::Cover)),
            None => frame
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("♪"),
        }
    }

    /// Título de una sección, en mayúsculas pequeñas.
    fn section_title(text: String, cx: &App) -> Div {
        div()
            .text_xs()
            .font_semibold()
            .text_color(cx.theme().muted_foreground)
            .child(text.to_uppercase())
    }

    fn now_playing(&self, music: &MusicModel, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let secondary = cx.theme().secondary;
        let playing = music.now_playing.as_ref();
        let paused = playing.is_some_and(|playing| playing.paused);
        let has_track = playing.is_some();

        let mut info = v_flex().flex_1().min_w(px(0.0)).gap_1();
        match playing {
            Some(playing) => {
                let track = &playing.entry.track;
                let mut title = h_flex().gap_2().items_center().child(
                    div()
                        .text_2xl()
                        .font_semibold()
                        .truncate()
                        .child(SharedString::from(track.title.clone())),
                );
                if playing.paused {
                    title = title.child(Tag::warning().child(t!("music-paused")));
                }
                let elapsed = playing.position.unwrap_or_default();
                let percent = if track.duration.is_zero() {
                    0.0
                } else {
                    (elapsed.as_secs_f32() / track.duration.as_secs_f32() * 100.0).clamp(0.0, 100.0)
                };
                info = info
                    .child(title)
                    .child(
                        div()
                            .text_color(muted)
                            .truncate()
                            .child(SharedString::from(track.artist.clone())),
                    )
                    .child(div().text_sm().text_color(muted).child(t!(
                        "music-requested-by",
                        name = requested_by(&playing.entry)
                    )))
                    .child(Progress::new("music-progress").value(percent))
                    .child(
                        h_flex()
                            .justify_between()
                            .text_xs()
                            .text_color(muted)
                            .child(clock(elapsed))
                            .child(clock(track.duration)),
                    );
            }
            None => {
                info = info.child(div().text_color(muted).child(t!("music-nothing-playing")));
            }
        }
        let volume = self.pending_volume.unwrap_or(music.volume);
        let (play_icon, play_tip) = if paused {
            (CatalogIcon::Play, t!("music-resume"))
        } else {
            (CatalogIcon::Pause, t!("music-pause"))
        };
        info = info.child(
            h_flex()
                .gap_2()
                .items_center()
                .pt_1()
                .child(pressable(
                    "press-music-pause",
                    Button::new("music-pause")
                        .primary()
                        .large()
                        .rounded_full()
                        .icon(Icon::new(play_icon))
                        .tooltip(play_tip)
                        .disabled(!has_track)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let result = this.bridge.music_pause(!paused);
                            this.note(result);
                            cx.notify();
                        })),
                ))
                .child(pressable(
                    "press-music-skip",
                    Button::new("music-skip")
                        .ghost()
                        .large()
                        .rounded_full()
                        .icon(Icon::new(CatalogIcon::SkipForward))
                        .tooltip(t!("music-skip"))
                        .disabled(!has_track)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let result = this.bridge.music_skip();
                            this.note(result);
                            cx.notify();
                        })),
                ))
                .child(div().w(px(12.0)))
                .child(
                    Icon::new(if volume == 0 {
                        CatalogIcon::VolumeX
                    } else {
                        CatalogIcon::Volume2
                    })
                    .size_4()
                    .text_color(muted),
                )
                .child(div().w(px(160.0)).child(Slider::new(&self.volume)))
                .child(div().w(px(44.0)).text_sm().child(format!("{volume}%"))),
        );

        let mut left = v_flex().flex_1().min_w(px(360.0)).gap_2().child(
            h_flex()
                .gap_4()
                .items_start()
                .child(self.cover(playing.map(|playing| &playing.entry.track), 128.0, cx))
                .child(info),
        );
        if let Some(failure) = &music.failure {
            left = left.child(
                div()
                    .text_sm()
                    .text_color(danger)
                    .child(t!("music-last-failure", reason = failure.as_str())),
            );
        }

        let mut next = v_flex()
            .w(px(300.0))
            .flex_none()
            .gap_2()
            .child(Self::section_title(t!("music-up-next"), cx));
        if music.queue.is_empty() {
            next = next.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-queue-empty")),
            );
        }
        for entry in music.queue.iter().take(UP_NEXT) {
            next = next.child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .p_2()
                    .rounded_lg()
                    .bg(secondary)
                    .child(self.cover(Some(&entry.track), 40.0, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .truncate()
                                    .child(SharedString::from(entry.track.title.clone())),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(SharedString::from(entry.track.artist.clone())),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(clock(entry.track.duration)),
                    ),
            );
        }
        let more = music.queue.len().saturating_sub(UP_NEXT);
        if more > 0 {
            next = next.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(t!("music-up-next-more", count = more)),
            );
        }

        card(cx).child(
            h_flex()
                .gap_6()
                .items_start()
                .flex_wrap()
                .child(left)
                .child(next),
        )
    }

    /// Cuadrícula de las últimas pistas con su carátula; tocar una la pone en la cola.
    fn recent_card(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let recent = self.state.read(cx).music_history.recent.clone();
        let mut panel = card(cx).child(Self::section_title(t!("music-recent-title"), cx));
        if recent.is_empty() {
            return panel.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-recent-empty")),
            );
        }
        let mut grid = h_flex().gap_3().flex_wrap();
        for (index, track) in recent.into_iter().enumerate() {
            let cover = self.cover(Some(&track), 96.0, cx);
            let caption = SharedString::from(track.title.clone());
            grid = grid.child(
                v_flex()
                    .id(("music-recent", index))
                    .w(px(96.0))
                    .gap_1()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let result = this.bridge.music_enqueue(track.clone());
                        this.note(result);
                        cx.notify();
                    }))
                    .child(cover)
                    .child(div().text_xs().truncate().child(caption)),
            );
        }
        panel = panel.child(grid);
        panel.child(
            div()
                .text_xs()
                .text_color(muted)
                .child(t!("music-click-to-queue")),
        )
    }

    /// Las pistas que más veces sonaron, con su puesto; tocar una la pone en la cola.
    fn trending_card(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let secondary = cx.theme().secondary;
        let top = self.state.read(cx).music_history.top.clone();
        let mut panel = card(cx).child(Self::section_title(t!("music-trending-title"), cx));
        if top.is_empty() {
            return panel.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-trending-empty")),
            );
        }
        for (index, item) in top.into_iter().enumerate() {
            let cover = self.cover(Some(&item.track), 40.0, cx);
            let label = SharedString::from(format!("{} - {}", item.track.title, item.track.artist));
            let plays = t!("music-plays", count = item.plays);
            let track = item.track;
            panel = panel.child(
                h_flex()
                    .id(("music-trending", index))
                    .gap_3()
                    .items_center()
                    .p_2()
                    .rounded_lg()
                    .bg(secondary)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let result = this.bridge.music_enqueue(track.clone());
                        this.note(result);
                        cx.notify();
                    }))
                    .child(cover)
                    .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
                    .child(div().text_xs().text_color(muted).child(plays))
                    .child(
                        div()
                            .w(px(32.0))
                            .text_sm()
                            .font_semibold()
                            .text_color(muted)
                            .child(format!("#{}", index + 1)),
                    ),
            );
        }
        panel
    }

    fn request_row(&self, cx: &mut Context<Self>) -> Div {
        card(cx)
            .child(div().font_semibold().child(t!("music-request-title")))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.request)))
                    .child(pressable(
                        "press-music-request",
                        Button::new("music-request")
                            .primary()
                            .label(t!("music-request"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_request(window, cx)),
                            ),
                    )),
            )
    }

    fn queue_card(&self, music: &MusicModel, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let mut panel = card(cx).child(
            div()
                .font_semibold()
                .child(t!("music-queue-title", count = music.queue.len())),
        );
        if music.queue.is_empty() {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-queue-empty")),
            );
        }
        for (index, entry) in music.queue.iter().enumerate() {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(24.0))
                            .text_sm()
                            .text_color(muted)
                            .child((index + 1).to_string()),
                    )
                    .child(self.cover(Some(&entry.track), 36.0, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .truncate()
                                    .child(SharedString::from(entry.track.title.clone())),
                            )
                            .child(div().text_xs().text_color(muted).truncate().child(
                                SharedString::from(format!(
                                    "{} · {}",
                                    entry.track.artist,
                                    clock(entry.track.duration)
                                )),
                            )),
                    )
                    .child(Tag::secondary().outline().child(requested_by(entry))),
            );
        }
        panel
    }

    fn playlists_card(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let library = self.state.read(cx).music_library.clone();
        let data = library.data();
        let selected_name = data.selected.as_ref().map(|open| open.name.clone());
        let mut panel = card(cx)
            .child(div().font_semibold().child(t!("music-playlists-title")))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.new_playlist)))
                    .child(pressable(
                        "press-music-playlist-create",
                        Button::new("music-playlist-create")
                            .label(t!("music-playlist-create"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_new_playlist(window, cx);
                            })),
                    )),
            );
        if let Some(error) = &data.error {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(t!("music-playlists-read-failed", reason = error.as_str())),
            );
        } else if !data.loaded {
            panel = panel.child(div().text_sm().text_color(muted).child(t!("music-loading")));
        } else if data.playlists.is_empty() {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-playlists-empty")),
            );
        }
        let mut list = h_flex().gap_1().flex_wrap();
        for (index, playlist) in data.playlists.iter().enumerate() {
            let name = playlist.name.clone();
            list = list.child(pressable(
                ("press-music-playlist", index),
                Button::new(("music-playlist", index))
                    .small()
                    .label(format!("{} ({})", playlist.name, playlist.tracks))
                    .selected(selected_name.as_deref() == Some(playlist.name.as_str()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let result = this.bridge.load_music_library(Some(name.clone()));
                        this.note(result);
                        cx.notify();
                    })),
            ));
        }
        panel = panel.child(list);
        if let Some(open) = &data.selected {
            panel = panel.child(self.playlist_detail(open, cx));
        }
        panel
    }

    fn playlist_detail(&self, open: &PlaylistContents, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let (play_name, front_name, delete_name, add_name) = (
            open.name.clone(),
            open.name.clone(),
            open.name.clone(),
            open.name.clone(),
        );
        let mut detail = v_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .font_semibold()
                            .truncate()
                            .child(SharedString::from(open.name.clone())),
                    )
                    .child(pressable(
                        "press-music-playlist-play",
                        Button::new("music-playlist-play")
                            .small()
                            .primary()
                            .label(t!("music-playlist-play"))
                            .disabled(open.tracks.is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let result = this.bridge.play_playlist(play_name.clone(), false);
                                this.note(result);
                                cx.notify();
                            })),
                    ))
                    .child(pressable(
                        "press-music-playlist-front",
                        Button::new("music-playlist-front")
                            .small()
                            .label(t!("music-playlist-play-first"))
                            .disabled(open.tracks.is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let result = this.bridge.play_playlist(front_name.clone(), true);
                                this.note(result);
                                cx.notify();
                            })),
                    ))
                    .child(pressable(
                        "press-music-playlist-delete",
                        Button::new("music-playlist-delete")
                            .small()
                            .danger()
                            .label(t!("music-delete"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(delete_name.clone(), window, cx);
                            })),
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.add_track)))
                    .child(pressable(
                        "press-music-playlist-add",
                        Button::new("music-playlist-add")
                            .label(t!("music-playlist-add"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_add_track(add_name.clone(), window, cx);
                            })),
                    )),
            );
        if open.tracks.is_empty() {
            detail = detail.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("music-playlist-empty")),
            );
        }
        for (index, track) in open.tracks.iter().enumerate() {
            detail = detail.child(self.track_row(&open.name, index, track, cx));
        }
        detail
    }

    fn track_row(
        &self,
        playlist: &str,
        index: usize,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        let name = playlist.to_owned();
        h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(24.0))
                    .text_sm()
                    .text_color(muted)
                    .child((index + 1).to_string()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .child(SharedString::from(track.title.clone())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(SharedString::from(format!(
                                "{} · {}",
                                track.artist,
                                clock(track.duration)
                            ))),
                    ),
            )
            .child(pressable(
                ("press-music-track-remove", index),
                Button::new(("music-track-remove", index))
                    .small()
                    .label(t!("music-playlist-remove"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let result = this.bridge.remove_from_playlist(name.clone(), index + 1);
                        this.note(result);
                        cx.notify();
                    })),
            ))
    }
}

impl Render for MusicView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, success) = (theme.muted_foreground, theme.danger, theme.success);
        let model = self.state.read(cx);
        let music = model.music.clone();
        let feedback = model.music_library.feedback().cloned();

        let mut page = v_flex()
            .id("music")
            .size_full()
            .overflow_y_scroll()
            .px_4()
            .pb_4()
            .gap_4();
        if !music.available {
            return page
                .child(card(cx).child(div().text_color(muted).child(t!("music-disabled"))))
                .into_any_element();
        }
        page = page
            .child(self.now_playing(&music, cx))
            .child(self.recent_card(cx))
            .child(self.trending_card(cx))
            .child(self.request_row(cx));
        let line = match (&self.launch_error, &feedback) {
            (Some(error), _) => Some((error.clone(), danger)),
            (None, Some(feedback)) => Some((
                feedback.text.clone(),
                if feedback.ok { success } else { danger },
            )),
            (None, None) => None,
        };
        if let Some((text, color)) = line {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(color)
                    .child(SharedString::from(text)),
            );
        }
        page.child(
            h_flex()
                .gap_4()
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.queue_card(&music, cx)),
                )
                .child(div().flex_1().min_w(px(0.0)).child(self.playlists_card(cx))),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_duraciones_se_escriben_como_reloj() {
        assert_eq!(clock(Duration::from_secs(0)), "0:00");
        assert_eq!(clock(Duration::from_secs(65)), "1:05");
        assert_eq!(clock(Duration::from_secs(3599)), "59:59");
        assert_eq!(clock(Duration::from_secs(3600)), "1:00:00");
        assert_eq!(clock(Duration::from_secs(3 * 3600 + 7 * 60 + 9)), "3:07:09");
    }
}
