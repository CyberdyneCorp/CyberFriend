//! What the Discord surface says about a CyberWealth connected-app key.
//!
//! Every reply names the key by its last four characters at most. None repeats the key, and none is
//! produced by a model: a message carrying a key is answered here, before anything could reach a
//! prompt, a trace or memory.
use cyberfriend_core::app::{
    language::Language,
    personal_keys::{ConnectOutcome, ConnectResult},
};

use super::wording::say;

/// The reply to a key sent in a DM or with `/connect`. `None`: keys are off here.
pub fn connect_reply(outcome: Option<&ConnectOutcome>, language: Language) -> String {
    let Some(outcome) = outcome else {
        return unavailable(language);
    };
    match (outcome.result, &outcome.held) {
        (ConnectResult::Connected, Some(held)) => connected(&held.last4, language),
        (ConnectResult::Refused, _) => say!(
            language,
            "You've opted out, so I don't store anything you send, this key included. Nothing was \
             saved.",
            "Você optou por sair, então não guardo nada do que você manda, nem esta chave. Nada \
             foi salvo.",
        ),
        (ConnectResult::NotDirect, _) => not_direct(language),
        (ConnectResult::Connected | ConnectResult::Malformed, _) => say!(
            language,
            "That doesn't look like a complete CyberWealth key (`cwk_live_…`), so I saved nothing. \
             Copy the whole key from CyberWealth → Settings → Connected apps and send it here.",
            "Isso não parece uma chave completa do CyberWealth (`cwk_live_…`), então não salvei \
             nada. Copie a chave inteira em CyberWealth → Configurações → Apps conectados e mande \
             aqui.",
        ),
    }
}

fn connected(last4: &str, language: Language) -> String {
    say!(
        language,
        "Connected your CyberWealth key ending `{last4}`. I use it only here, in our direct \
         messages, when you ask about your own finances, and I never show it back. You can delete \
         your message now. `/forget` or `/privacy` removes the key.",
        "Conectei sua chave do CyberWealth terminando em `{last4}`. Eu só uso ela aqui, nas nossas \
         mensagens diretas, quando você pergunta sobre as suas finanças, e nunca mostro ela de \
         volta. Você já pode apagar sua mensagem. `/forget` ou `/privacy` removem a chave.",
    )
}

pub fn unavailable(language: Language) -> String {
    say!(
        language,
        "I can't store keys on this deployment, so nothing was saved. You can delete your message.",
        "Não consigo guardar chaves nesta instalação, então nada foi salvo. Você pode apagar sua \
         mensagem.",
    )
}

pub fn not_direct(language: Language) -> String {
    say!(
        language,
        "I only take keys in a direct message with me. Nothing was saved; send it to me in a DM.",
        "Só aceito chaves numa mensagem direta comigo. Nada foi salvo; mande numa DM.",
    )
}

pub fn forgotten(language: Language) -> String {
    say!(
        language,
        "Your CyberWealth key was deleted too.",
        "Sua chave do CyberWealth também foi apagada.",
    )
}

/// Sent to somebody who posted a key where others read it.
pub fn channel_warning(channel: &str, language: Language) -> String {
    say!(
        language,
        "Your message in {channel} looks like it contains a CyberWealth key. I didn't save or \
         archive it, but everyone in that channel can read it: delete the message, revoke the key \
         in CyberWealth → Settings → Connected apps, and send a new one only here, in a direct \
         message.",
        "Sua mensagem em {channel} parece ter uma chave do CyberWealth. Não salvei nem arquivei, \
         mas todo mundo no canal pode ler: apague a mensagem, revogue a chave em CyberWealth → \
         Configurações → Apps conectados e mande uma nova só aqui, numa mensagem direta.",
    )
}
