//! `org.freedesktop.impl.portal.Access`: "may this application …?", the
//! dialog xdg-desktop-portal shows before a non-interactive screenshot
//! (and for other portals that ask a plain yes or no). The question goes
//! to the `Ui` (the scene `portal/access.scn`), unless `access` in
//! `portal.toml` (`VICTI_PORTAL_ACCESS`) answers it: `grant` or `deny`.
//!
//! Options: `deny_label`, `grant_label`, `icon` (a symbolic icon name),
//! `choices` (`a(ssa(ss)s)`): a choice with no options is a switch, shown;
//! the others are answered with their initial value. `modal` is always
//! true here: the dialog covers the output.

use std::{collections::HashMap, sync::Arc};

use zbus::{
    interface,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use super::{
    Portal, Results, option,
    response::{CANCELLED, OTHER, SUCCESS},
    session::RequestGuard,
    value,
};
use crate::picker::{AccessQuestion, Cancel};

type Choice = (String, String, Vec<(String, String)>, String);
/// A switch: id, label, initially on.
type Toggle = (String, String, bool);
/// An answer: id, value.
type Picked = (String, String);

pub struct Access {
    portal: Arc<Portal>,
}

impl Access {
    pub fn new(portal: Arc<Portal>) -> Self {
        Self { portal }
    }
}

/// The switches among `choices` (id, label, initially on), and every
/// choice's initial answer.
pub fn read_choices(choices: &[Choice]) -> (Vec<Toggle>, Vec<Picked>) {
    let toggles = choices
        .iter()
        .filter(|(_, _, options, _)| options.is_empty())
        .map(|(id, label, _, initial)| (id.clone(), label.clone(), initial == "true"))
        .collect();
    let initial = choices
        .iter()
        .map(|(id, _, _, initial)| (id.clone(), initial.clone()))
        .collect();
    (toggles, initial)
}

#[interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        title: String,
        subtitle: String,
        body: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<(u32, Results)> {
        super::from_frontend(conn, &header).await?;
        Ok(async {
            tracing::info!(app_id, title, "AccessDialog");
            let choices: Vec<Choice> = option(&options, "choices").unwrap_or_default();
            let (toggles, initial) = read_choices(&choices);
            let question = AccessQuestion {
                app_id,
                title,
                subtitle,
                body,
                icon: option(&options, "icon").unwrap_or_default(),
                grant_label: option(&options, "grant_label").unwrap_or_default(),
                deny_label: option(&options, "deny_label").unwrap_or_default(),
                toggles,
                picture: None,
            };
            let answer = match self.portal.config.access_answer() {
                _ if self.portal.locked().await => {
                    Err(anyhow::anyhow!("the session is locked: no dialog is shown"))
                }
                Some(granted) => {
                    tracing::info!(granted, "Access answered as configured");
                    Ok(crate::picker::AccessAnswer {
                        granted,
                        toggles: Vec::new(),
                    })
                }
                None => {
                    let request = RequestGuard::new(conn, &handle).await;
                    let cancel = Cancel(Arc::clone(&request.cancelled));
                    let answer = self.portal.ui.access(question, cancel).await;
                    request.finish().await;
                    answer
                }
            };
            match answer {
                Ok(a) if a.granted => {
                    // Every choice: the switches as left, the rest as they came.
                    let picked: Vec<(String, String)> = initial
                        .into_iter()
                        .map(|(id, v)| {
                            let v = a
                                .toggles
                                .iter()
                                .find(|(t, _)| *t == id)
                                .map(|(_, v)| v.clone())
                                .unwrap_or(v);
                            (id, v)
                        })
                        .collect();
                    let mut results = Results::new();
                    results.insert("choices".into(), value(picked));
                    (SUCCESS, results)
                }
                Ok(_) => (CANCELLED, Results::new()),
                Err(err) => {
                    tracing::warn!("AccessDialog failed: {err:#}");
                    (OTHER, Results::new())
                }
            }
        }
        .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_the_choices_without_options() {
        let choices = vec![
            (
                "save".to_string(),
                "Save it".to_string(),
                vec![],
                "true".to_string(),
            ),
            (
                "format".to_string(),
                "Format".to_string(),
                vec![("png".into(), "PNG".into())],
                "png".to_string(),
            ),
        ];
        let (toggles, initial) = read_choices(&choices);
        assert_eq!(toggles, vec![("save".into(), "Save it".into(), true)]);
        assert_eq!(
            initial,
            vec![
                ("save".into(), "true".into()),
                ("format".into(), "png".into())
            ]
        );
    }
}
