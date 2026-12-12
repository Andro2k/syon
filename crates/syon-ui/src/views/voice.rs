//! Pantalla de Voz (diseño 016 y ADR-0047): probar una frase, elegir la voz y descargar más voces.
//!
//! La vista solo manda órdenes al puente y dibuja `UiState::voices`; la voz elegida es la de los ajustes.

use crate::i18n::t;
use crate::press::pressable;
use crate::{bridge::EngineBridge, models::UiState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    tag::Tag,
    v_flex,
};
use gpui_kit::{
    App, Context, Div, Entity, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div, prelude::*, px,
};
use std::{io, rc::Rc};
use syon_app::{VoiceEntry, VoiceGender};

/// Qué voces descargables se ven.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Female,
    Male,
    Installed,
}

impl Filter {
    const ALL: [Self; 4] = [Self::All, Self::Female, Self::Male, Self::Installed];

    fn label(self) -> String {
        match self {
            Self::All => t!("voice-filter-all"),
            Self::Female => t!("voice-filter-female"),
            Self::Male => t!("voice-filter-male"),
            Self::Installed => t!("voice-filter-installed"),
        }
    }

    fn shows(self, entry: &VoiceEntry) -> bool {
        match self {
            Self::All => true,
            Self::Female => entry.gender == VoiceGender::Female,
            Self::Male => entry.gender == VoiceGender::Male,
            Self::Installed => entry.installed,
        }
    }
}

/// Cómo suena la voz, en una línea.
fn description(entry: &VoiceEntry) -> String {
    let female = entry.gender == VoiceGender::Female;
    match (female, entry.age) {
        (true, Some(age)) => t!("voice-female-age", age = age),
        (false, Some(age)) => t!("voice-male-age", age = age),
        (true, None) => t!("voice-female"),
        (false, None) => t!("voice-male"),
    }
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

/// Vista de la pantalla de voz.
pub(crate) struct VoiceView {
    state: Entity<UiState>,
    bridge: Rc<EngineBridge>,
    phrase: Entity<InputState>,
    filter: Filter,
    /// Por qué no se pudo lanzar la última orden (el hilo no arrancó).
    launch_error: Option<String>,
    _observe: Subscription,
}

impl VoiceView {
    pub(crate) fn new(
        state: Entity<UiState>,
        bridge: Rc<EngineBridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let phrase = cx.new(|cx| InputState::new(window, cx).placeholder(t!("voice-phrase-hint")));
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        let mut view = Self {
            state,
            bridge,
            phrase,
            filter: Filter::All,
            launch_error: None,
            _observe: observe,
        };
        let result = view.bridge.load_voices();
        view.note(result);
        view
    }

    /// Guarda el motivo si la orden no se pudo lanzar; si salió, borra el anterior.
    fn note(&mut self, result: io::Result<()>) {
        self.launch_error = result
            .err()
            .map(|error| t!("voice-launch-failed", error = error.to_string()));
    }

    fn preview(&mut self, voice: u32, cx: &mut Context<Self>) {
        let typed = self.phrase.read(cx).value().trim().to_owned();
        let text = if typed.is_empty() {
            t!("voice-sample")
        } else {
            typed
        };
        let result = self.bridge.preview_voice(voice, text);
        self.note(result);
        cx.notify();
    }

    fn header(&self, selected: u32, cx: &mut Context<Self>) -> Div {
        let model = self.state.read(cx);
        let name = model
            .voices
            .entries
            .iter()
            .find(|entry| entry.id == selected)
            .map_or_else(String::new, |entry| entry.name.clone());
        card(cx)
            .child(div().child(t!("voice-current", name = name)))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.phrase)))
                    .child(pressable(
                        "press-voice-test",
                        Button::new("voice-test")
                            .primary()
                            .label(t!("voice-test"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.preview(selected, cx)),
                            ),
                    ))
                    .child(pressable(
                        "press-voice-stop",
                        Button::new("voice-stop")
                            .label(t!("voice-stop"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let result = this.bridge.stop_voice();
                                this.note(result);
                                cx.notify();
                            })),
                    )),
            )
    }

    /// La ficha de una voz, con los botones que le tocan según esté descargada o en uso.
    fn tile(
        &self,
        entry: &VoiceEntry,
        selected: u32,
        downloading: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = entry.id;
        let index = id as usize;
        let mut actions = h_flex().gap_1().items_center();
        if entry.installed {
            actions = actions.child(pressable(
                ("press-voice-try", index),
                Button::new(("voice-try", index))
                    .small()
                    .label(t!("voice-try"))
                    .on_click(cx.listener(move |this, _, _, cx| this.preview(id, cx))),
            ));
            if id == selected {
                actions = actions.child(Tag::primary().child(t!("voice-in-use")));
            } else {
                actions = actions.child(pressable(
                    ("press-voice-use", index),
                    Button::new(("voice-use", index))
                        .small()
                        .primary()
                        .label(t!("voice-use"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let result = this.bridge.save_voice(id);
                            this.note(result);
                            cx.notify();
                        })),
                ));
                if !entry.built_in {
                    actions = actions.child(pressable(
                        ("press-voice-remove", index),
                        Button::new(("voice-remove", index))
                            .small()
                            .ghost()
                            .label(t!("voice-remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let result = this.bridge.remove_voice(id);
                                this.note(result);
                                cx.notify();
                            })),
                    ));
                }
            }
        } else {
            actions = actions.child(pressable(
                ("press-voice-download", index),
                Button::new(("voice-download", index))
                    .small()
                    .label(if downloading {
                        t!("voice-downloading")
                    } else {
                        t!("voice-download")
                    })
                    .disabled(downloading)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let result = this.bridge.download_voice(id);
                        this.note(result);
                        cx.notify();
                    })),
            ));
        }
        card(cx)
            .w(px(220.0))
            .child(div().child(SharedString::from(entry.name.clone())))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(description(entry)),
            )
            .child(actions)
    }
}

impl Render for VoiceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, warning) = (theme.muted_foreground, theme.danger, theme.warning);
        let model = self.state.read(cx);
        let voices = model.voices.clone();
        let tts = &model.settings.settings.tts;
        let (enabled, selected) = (tts.enabled, tts.supertonic.voice);
        let rejected = model.settings.reload_error.clone();
        let loaded = !voices.entries.is_empty();

        let mut page = v_flex()
            .id("voice")
            .size_full()
            .overflow_y_scroll()
            .px_4()
            .pb_4()
            .gap_4();
        if loaded && !voices.model_installed {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(warning)
                    .child(t!("voice-model-missing")),
            );
        }
        if !enabled {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("voice-tts-disabled")),
            );
        }
        page = page.child(self.header(selected, cx));
        for error in [&self.launch_error, &voices.error, &rejected]
            .into_iter()
            .flatten()
        {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(danger)
                    .child(SharedString::from(error.clone())),
            );
        }

        let mut built_in = h_flex().gap_3().flex_wrap().items_start();
        for entry in voices.entries.iter().filter(|entry| entry.built_in) {
            built_in = built_in.child(self.tile(entry, selected, false, cx));
        }

        let mut filters = h_flex().gap_1();
        for (index, filter) in Filter::ALL.into_iter().enumerate() {
            filters = filters.child(pressable(
                ("press-voice-filter", index),
                Button::new(("voice-filter", index))
                    .small()
                    .ghost()
                    .label(filter.label())
                    .selected(self.filter == filter)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.filter = filter;
                        cx.notify();
                    })),
            ));
        }
        let mut extra = h_flex().gap_3().flex_wrap().items_start();
        let mut shown = 0;
        for entry in voices
            .entries
            .iter()
            .filter(|entry| !entry.built_in && self.filter.shows(entry))
        {
            let downloading = voices.downloading.contains(&entry.id);
            extra = extra.child(self.tile(entry, selected, downloading, cx));
            shown += 1;
        }
        if loaded && shown == 0 {
            extra = extra.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("voice-filter-empty")),
            );
        }

        page.child(div().child(t!("voice-built-in")))
            .child(built_in)
            .child(div().child(t!("voice-extra")))
            .child(div().text_xs().text_color(muted).child(t!("voice-license")))
            .child(filters)
            .child(extra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(gender: VoiceGender, installed: bool) -> VoiceEntry {
        VoiceEntry {
            id: 10,
            name: "P00".to_owned(),
            gender,
            age: None,
            built_in: false,
            installed,
        }
    }

    #[test]
    fn cada_filtro_muestra_solo_sus_voces() {
        let female = entry(VoiceGender::Female, false);
        let male = entry(VoiceGender::Male, true);
        assert!(Filter::All.shows(&female) && Filter::All.shows(&male));
        assert!(Filter::Female.shows(&female) && !Filter::Female.shows(&male));
        assert!(Filter::Male.shows(&male) && !Filter::Male.shows(&female));
        assert!(Filter::Installed.shows(&male) && !Filter::Installed.shows(&female));
    }
}
