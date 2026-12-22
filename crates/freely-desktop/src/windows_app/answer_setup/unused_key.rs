//! A key that stayed in Windows Credential Manager after the connection it
//! belonged to was replaced. The page that says so tries again on request.
use crate::windows_app::accessibility::Target;
use crate::windows_app::speech_setup::retire_speech_key;
use crate::windows_app::view::setup::parts::{Press, Ui};
use crate::windows_app::view::Style;
use freely_desktop::custom_answer::retire_displaced_credentials;
use freely_desktop::kit::Role;
use freely_desktop::theme::Tone;
use freely_storage::{
    ApiAnswerSettings, CloudSpeechSettings, CustomAnswerSettings, DesktopSettingsStore,
};
use gpui::Div;

/// The connection a key was for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Retired {
    Api(ApiAnswerSettings),
    Custom(CustomAnswerSettings),
    Speech(CloudSpeechSettings),
}

impl Retired {
    /// Deletes the key, unless a saved connection uses it again. True once
    /// nothing is left to delete.
    fn retire(&self, store: &DesktopSettingsStore) -> bool {
        match self {
            Self::Api(api) => retire_displaced_credentials(store, Some(api.clone()), None),
            Self::Custom(custom) => retire_displaced_credentials(store, None, Some(custom.clone())),
            Self::Speech(speech) => retire_speech_key(store, speech),
        }
        .is_ok()
    }
}

/// How the last attempt to delete the key ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// It failed as the connection was replaced.
    Left,
    /// It failed on request too.
    LeftAgain,
    Removed,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::windows_app) struct UnusedKey {
    left: Vec<Retired>,
    outcome: Outcome,
}

impl UnusedKey {
    /// The keys that are still there. None when all of them are gone.
    pub(in crate::windows_app) fn of(left: impl IntoIterator<Item = Retired>) -> Option<Self> {
        let left = left.into_iter().collect::<Vec<_>>();
        (!left.is_empty()).then_some(Self {
            left,
            outcome: Outcome::Left,
        })
    }

    /// Retires what an answer connection displaced, and keeps what stayed.
    pub(in crate::windows_app) fn after_answers(
        store: &DesktopSettingsStore,
        api: Option<ApiAnswerSettings>,
        custom: Option<CustomAnswerSettings>,
    ) -> Option<Self> {
        let displaced = api.map(Retired::Api).into_iter();
        Self::of(
            displaced
                .chain(custom.map(Retired::Custom))
                .filter(|retired| !retired.retire(store)),
        )
    }

    /// Tries once more. It asks nothing: Freely was deleting this key when
    /// Windows refused.
    pub(in crate::windows_app) fn remove(&mut self, store: &DesktopSettingsStore) {
        self.remove_with(|retired| retired.retire(store));
    }

    fn remove_with(&mut self, retire: impl Fn(&Retired) -> bool) {
        if self.outcome == Outcome::Removed {
            return;
        }
        self.left.retain(|retired| !retire(retired));
        self.outcome = match self.left.is_empty() {
            true => Outcome::Removed,
            false => Outcome::LeftAgain,
        };
    }

    fn words(&self, style: Style) -> (Tone, &'static str) {
        match self.outcome {
            Outcome::Left => (Tone::Warning, still_there(style)),
            Outcome::LeftAgain => (
                Tone::Warning,
                style.t(
                    "The unused key still couldn't be removed. Try again later, or remove it in Windows Credential Manager.",
                    "Неиспользуемый ключ по-прежнему не удалось удалить. Повторите позже или удалите его в диспетчере учётных данных Windows.",
                ),
            ),
            Outcome::Removed => (
                Tone::Success,
                style.t(
                    "The unused key was removed from Windows Credential Manager.",
                    "Неиспользуемый ключ удалён из диспетчера учётных данных Windows.",
                ),
            ),
        }
    }
}

fn still_there(style: Style) -> &'static str {
    style.t(
        "A key that Freely no longer uses is still in Windows Credential Manager.",
        "В диспетчере учётных данных Windows остался ключ, который Freely больше не использует.",
    )
}

/// Says what became of the key, with the button that tries again while it is
/// still there. Without a `key` nobody knows which one stayed.
pub(in crate::windows_app) fn notice(
    ui: Ui<'_>,
    status: Target,
    key: Option<&UnusedKey>,
    id: &'static str,
    again: Press,
) -> Div {
    let (tone, copy) = key.map_or((Tone::Warning, still_there(ui.style)), |key| {
        key.words(ui.style)
    });
    let fix = key.filter(|key| key.outcome != Outcome::Removed).map(|_| {
        let label = ui.tr("Remove unused key", "Удалить ненужный ключ");
        ui.button(id, label, Role::Secondary, None, again)
    });
    ui.announced(status, tone, copy, fix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{ApiAnswerProvider, CloudSpeechProvider, CloudSpeechRegion};

    #[test]
    fn an_unused_key_is_offered_until_windows_deletes_it() {
        assert_eq!(UnusedKey::of([]), None);
        let api = Retired::Api(ApiAnswerSettings::new(
            ApiAnswerProvider::Mistral,
            "model".into(),
        ));
        let speech = Retired::Speech(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        let mut key = UnusedKey::of([api.clone(), speech.clone()]).unwrap();
        assert_eq!(key.outcome, Outcome::Left);
        // One of the two is gone. The next attempt asks only for the other.
        key.remove_with(|retired| *retired == api);
        assert_eq!(key.outcome, Outcome::LeftAgain);
        assert_eq!(key.left, [speech]);
        key.remove_with(|_| true);
        assert_eq!(key.outcome, Outcome::Removed);
        key.remove_with(|_| panic!("nothing is left to delete"));
    }
}
