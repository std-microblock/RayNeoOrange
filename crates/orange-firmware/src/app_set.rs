//! Static [`AppRegistry`] assembling all 5 independent RayNeoOrange OS application crates
//! (`HubApp`, `NavApp`, `ReaderApp`, `MusicApp`, `SettingsApp`) with zero dynamic dispatch
//! and minimal stack footprint on Cortex-M55.

use core::mem::MaybeUninit;

use orange_anim::DefaultAnimBank;
use orange_app_hub::HubApp;
use orange_app_music::MusicApp;
use orange_app_nav::NavApp;
use orange_app_reader::ReaderApp;
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, AppRegistry, OrangeApp, ShellCmdQueue, SystemSnapshot,
};
use orange_app_settings::SettingsApp;
use orange_protocol::AppPayload;
use orange_ui::{HitTable, RenderBackend, StateHasher, StereoPainter};

/// Complete RayNeoOrange OS application suite implementing [`AppRegistry`].
pub struct OrangeAppSet {
    pub hub: HubApp,
    pub nav: NavApp,
    pub reader: ReaderApp,
    pub music: MusicApp,
    pub settings: SettingsApp,
}

impl Default for OrangeAppSet {
    fn default() -> Self {
        Self::new()
    }
}

impl OrangeAppSet {
    /// Construct a fresh [`OrangeAppSet`] with all 5 built-in OS applications initialized
    /// (`NavApp`, `ReaderApp`, and `MusicApp` start in honest standby mode until live Companion
    /// packets arrive).
    pub fn new() -> Self {
        Self {
            hub: HubApp::new(),
            nav: NavApp::new_standby(),
            reader: ReaderApp::new_standby(),
            music: MusicApp::new_standby(),
            settings: SettingsApp::new(),
        }
    }

    /// Initialize an [`OrangeAppSet`] field-by-field directly into static `.bss` storage
    /// so the 32 KiB Cortex-M55 stack never holds the full ~12 KiB aggregate at once.
    pub fn init_in_place(slot: &mut MaybeUninit<Self>) -> &mut Self {
        let ptr = slot.as_mut_ptr();
        unsafe {
            core::ptr::addr_of_mut!((*ptr).hub).write(HubApp::new());
            core::ptr::addr_of_mut!((*ptr).nav).write(NavApp::new_standby());
            core::ptr::addr_of_mut!((*ptr).reader).write(ReaderApp::new_standby());
            core::ptr::addr_of_mut!((*ptr).music).write(MusicApp::new_standby());
            core::ptr::addr_of_mut!((*ptr).settings).write(SettingsApp::new());
            slot.assume_init_mut()
        }
    }
}

impl AppRegistry for OrangeAppSet {
    #[inline]
    fn capabilities(&self, id: AppId) -> AppCapabilities {
        match id {
            AppId::Hub => self.hub.capabilities(),
            AppId::Nav => self.nav.capabilities(),
            AppId::Reader => self.reader.capabilities(),
            AppId::Music => self.music.capabilities(),
            AppId::Settings => self.settings.capabilities(),
        }
    }

    #[inline]
    fn on_enter(&mut self, id: AppId, sys: &SystemSnapshot) {
        match id {
            AppId::Hub => self.hub.on_enter(sys),
            AppId::Nav => self.nav.on_enter(sys),
            AppId::Reader => self.reader.on_enter(sys),
            AppId::Music => self.music.on_enter(sys),
            AppId::Settings => self.settings.on_enter(sys),
        }
    }

    #[inline]
    fn on_exit(&mut self, id: AppId) {
        match id {
            AppId::Hub => self.hub.on_exit(),
            AppId::Nav => self.nav.on_exit(),
            AppId::Reader => self.reader.on_exit(),
            AppId::Music => self.music.on_exit(),
            AppId::Settings => self.settings.on_exit(),
        }
    }

    #[inline]
    fn on_input(
        &mut self,
        id: AppId,
        input: AppInput,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        match id {
            AppId::Hub => self.hub.on_input(input, sys, anim, cmds),
            AppId::Nav => self.nav.on_input(input, sys, anim, cmds),
            AppId::Reader => self.reader.on_input(input, sys, anim, cmds),
            AppId::Music => self.music.on_input(input, sys, anim, cmds),
            AppId::Settings => self.settings.on_input(input, sys, anim, cmds),
        }
    }

    #[inline]
    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    ) {
        match payload {
            AppPayload::Nav(_) => self.nav.on_protocol(payload, sys, cmds),
            AppPayload::Music(_) => self.music.on_protocol(payload, sys, cmds),
            AppPayload::Reader(_) => self.reader.on_protocol(payload, sys, cmds),
        }
    }

    #[inline]
    fn tick(
        &mut self,
        id: AppId,
        dt_s: f32,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        match id {
            AppId::Hub => self.hub.tick(dt_s, sys, anim, cmds),
            AppId::Nav => self.nav.tick(dt_s, sys, anim, cmds),
            AppId::Reader => self.reader.tick(dt_s, sys, anim, cmds),
            AppId::Music => self.music.tick(dt_s, sys, anim, cmds),
            AppId::Settings => self.settings.tick(dt_s, sys, anim, cmds),
        }
    }

    #[inline]
    fn state_hash(&self, id: AppId, hasher: &mut StateHasher) {
        match id {
            AppId::Hub => self.hub.state_hash(hasher),
            AppId::Nav => self.nav.state_hash(hasher),
            AppId::Reader => self.reader.state_hash(hasher),
            AppId::Music => self.music.state_hash(hasher),
            AppId::Settings => self.settings.state_hash(hasher),
        }
    }

    #[inline]
    fn render<B: RenderBackend>(
        &mut self,
        id: AppId,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    ) {
        match id {
            AppId::Hub => self.hub.render(painter, sys, anim, hits),
            AppId::Nav => self.nav.render(painter, sys, anim, hits),
            AppId::Reader => self.reader.render(painter, sys, anim, hits),
            AppId::Music => self.music.render(painter, sys, anim, hits),
            AppId::Settings => self.settings.render(painter, sys, anim, hits),
        }
    }
}
