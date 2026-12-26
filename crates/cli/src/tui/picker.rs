use super::{
    setup::{PROVIDERS, Setup, Step},
    setup_view::search_line,
    theme::{Theme, fit, window, wrap},
};
use protocol::{
    HostedProvider, ModelList, ModelName, ModelSettings, Price, RemoteModel, ServerKind, SignIn,
};
use ratatui::text::Line;

const REMEMBERED: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Cost {
    #[default]
    All,
    Free,
    Paid,
}

impl Cost {
    pub(super) fn next(self) -> Self {
        match self {
            Self::All => Self::Free,
            Self::Free => Self::Paid,
            Self::Paid => Self::All,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Free => "free",
            Self::Paid => "paid",
        }
    }

    fn admits(self, price: Price) -> bool {
        match self {
            Self::All => true,
            Self::Free => price == Price::Free,
            Self::Paid => matches!(price, Price::Paid { .. }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Now,
    Before,
    Able,
    Other,
    Typed,
}

#[derive(Debug)]
pub(super) enum Row<'a> {
    Model {
        id: &'a str,
        known: Option<&'a RemoteModel>,
        why: Why,
    },
    Rest(usize),
}

pub(super) fn remember(models: &mut Vec<ModelSettings>, model: &ModelSettings) {
    if matches!(model, ModelSettings::Mock { .. }) {
        return;
    }
    models.retain(|known| known != model);
    models.insert(0, model.clone());
    models.truncate(REMEMBERED);
}

pub(super) fn provider_of(model: &ModelSettings) -> Option<usize> {
    let ModelSettings::OpenaiCompatible {
        endpoint, server, ..
    } = model
    else {
        return None;
    };
    PROVIDERS.iter().position(|preset| match server.app() {
        Some(app) => preset.name == app,
        None => *server != ServerKind::Chatgpt && preset.endpoint == endpoint.url().as_str(),
    })
}

fn name_at<'a>(model: &'a ModelSettings, access: &HostedProvider) -> Option<&'a str> {
    match model {
        ModelSettings::OpenaiCompatible {
            name,
            endpoint,
            server,
            ..
        } if *endpoint == access.endpoint && *server == access.server => Some(name.as_str()),
        _ => None,
    }
}

pub(super) fn rows<'a>(
    setup: (&'a Option<ModelSettings>, &'a [ModelSettings]),
    access: &HostedProvider,
    list: &'a ModelList,
    (filter, cost, all): (&'a str, Cost, bool),
) -> Vec<Row<'a>> {
    let typed = filter.trim();
    let wanted = typed.to_lowercase();
    let mut found: Vec<Row<'a>> = Vec::new();
    let current = setup.0.iter().map(|model| (model, Why::Now));
    let before = setup.1.iter().map(|model| (model, Why::Before));
    for (model, why) in current.chain(before) {
        let Some(id) = name_at(model, access) else {
            continue;
        };
        let known = list.models.iter().find(|model| model.id == id);
        let price = known.map_or(Price::Unknown, |model| model.price);
        let listed = |row: &Row<'_>| matches!(row, Row::Model { id: other, .. } if *other == id);
        if id.to_lowercase().contains(&wanted) && cost.admits(price) && !found.iter().any(listed) {
            found.push(Row::Model { id, known, why });
        }
    }
    let used: Vec<&str> = found
        .iter()
        .filter_map(|row| match row {
            Row::Model { id, .. } => Some(*id),
            Row::Rest(_) => None,
        })
        .collect();
    let silent = list.models.iter().all(|model| model.tools != Some(true));
    let (mut able, mut other) = (Vec::new(), Vec::new());
    for model in &list.models {
        let name = model.name.as_deref().unwrap_or_default();
        let matches =
            model.id.to_lowercase().contains(&wanted) || name.to_lowercase().contains(&wanted);
        if !matches || !cost.admits(model.price) || used.contains(&model.id.as_str()) {
            continue;
        }
        let (into, why) = if model.tools == Some(true) {
            (&mut able, Why::Able)
        } else {
            (&mut other, Why::Other)
        };
        into.push(Row::Model {
            id: &model.id,
            known: Some(model),
            why,
        });
    }
    found.extend(able);
    if all || silent || !typed.is_empty() || other.is_empty() {
        found.extend(other);
    } else {
        found.push(Row::Rest(other.len()));
    }
    let exact = list.models.iter().any(|model| model.id == typed) || used.contains(&typed);
    if !typed.is_empty() && !exact && ModelName::try_from(typed.to_owned()).is_ok() {
        found.push(Row::Model {
            id: typed,
            known: None,
            why: Why::Typed,
        });
    }
    found
}

pub(super) fn models_of(provider: usize, access: HostedProvider, list: ModelList) -> Step {
    Step::Hosted {
        provider,
        access,
        list,
        filter: String::new(),
        cost: Cost::All,
        all: false,
        index: 0,
    }
}

pub(super) fn hosted_settings(
    access: &HostedProvider,
    list: &ModelList,
    model: &str,
) -> Result<ModelSettings, &'static str> {
    let mut settings = ModelSettings::openai(
        ModelName::try_from(model.to_owned())?,
        access.endpoint.clone(),
        access.api_key_env.clone(),
    );
    if let ModelSettings::OpenaiCompatible {
        server,
        stored_key,
        sign_in,
        ..
    } = &mut settings
    {
        *server = access.server;
        *sign_in = list.sign_in.as_ref().map(|now| now.kind);
        *stored_key = access.stored_key;
    }
    Ok(settings)
}

pub(super) fn draw(
    setup: &Setup,
    theme: &Theme,
    width: u16,
    room: usize,
    lines: &mut Vec<Line<'static>>,
) {
    let Step::Hosted {
        provider,
        access,
        list,
        filter,
        cost,
        all,
        index,
    } = &setup.step
    else {
        return;
    };
    let g = theme.glyphs;
    let across = usize::from(width);
    let prose = |text: &str, style| {
        wrap(text, across)
            .into_iter()
            .map(move |line| Line::styled(line, style))
            .collect::<Vec<_>>()
    };
    let name = PROVIDERS[*provider].name;
    let question = fit(&format!("which {name} model?"), across, g.ellipsis);
    lines.push(Line::styled(question, theme.strong));
    lines.push(search_line(theme, filter));
    let priced = list
        .models
        .iter()
        .any(|m| matches!(m.price, Price::Free | Price::Paid { .. }));
    let state = if let Some(now) = &list.sign_in {
        format!(
            "{}. To change that, use {name} itself, then press f5.",
            now.label
        )
    } else if list.models.iter().any(|m| m.price == Price::Plan) {
        "the models your plan offers".to_owned()
    } else if *cost != Cost::All {
        format!("only models listed as {}", cost.label())
    } else if priced {
        format!(
            "Prices are from {name}'s own list ({}), per million tokens, on the high side. A \
             token is about three quarters of a word.",
            age(list.fetched_at)
        )
    } else {
        format!(
            "what {name} offers {} list from {}",
            g.sep,
            age(list.fetched_at)
        )
    };
    lines.extend(prose(&state, theme.muted));
    let rows = rows(
        (&setup.current, &setup.recent),
        access,
        list,
        (filter, *cost, *all),
    );
    let known = |row: &Row<'_>| {
        !matches!(
            row,
            Row::Model {
                why: Why::Typed,
                ..
            }
        )
    };
    if !rows.iter().any(known) {
        let why = if !priced && *cost != Cost::All {
            "This provider does not say what its models cost. Press tab to see all."
        } else {
            "no model matches"
        };
        lines.extend(prose(why, theme.attention));
    }
    let shown = window(*index, rows.len(), room.saturating_sub(lines.len() + 1) / 2);
    let hidden = rows.len() - shown.len();
    for i in shown {
        let (title, about) = match &rows[i] {
            Row::Rest(count) => (
                format!("Show {count} more"),
                "models that may not be able to read files or act".to_owned(),
            ),
            Row::Model {
                id,
                why: Why::Typed,
                ..
            } => (
                format!("Use \"{id}\""),
                "not in the list; Ren checks it before using it".to_owned(),
            ),
            Row::Model { id, known, why } => (
                known
                    .and_then(|model| model.name.as_deref())
                    .unwrap_or(id)
                    .to_owned(),
                facts(*known, *why, access.server, g.sep),
            ),
        };
        lines.extend(theme.choice(i == *index, &title, &about, width));
    }
    if hidden > 0 {
        let more = format!("{hidden} more {} {} to see", g.sep, g.arrows);
        lines.push(Line::styled(more, theme.muted));
    }
}

fn age(fetched_at: u64) -> String {
    let now = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |t| t.as_millis() as u64);
    match now.saturating_sub(fetched_at) / 60_000 {
        0 => "just now".to_owned(),
        minutes @ 1..60 => format!("{minutes}m ago"),
        minutes @ 60..1440 => format!("{}h ago", minutes / 60),
        minutes => format!("{}d ago", minutes / 1440),
    }
}

fn facts(known: Option<&RemoteModel>, why: Why, server: ServerKind, sep: &str) -> String {
    let mut facts = Vec::new();
    match why {
        Why::Now => facts.push("in use now".to_owned()),
        Why::Before => facts.push("used before".to_owned()),
        Why::Able | Why::Other | Why::Typed => {}
    }
    if let Some(model) = known {
        let dollars = |micro: u64| micro as f64 / 1e6;
        match model.price {
            Price::Plan => facts.push(format!("part of {}", server.paid_by(SignIn::Plan))),
            Price::Free => facts.push("free".to_owned()),
            Price::Paid { input, output } => facts.push(format!(
                "reading ${:.2}, writing ${:.2}",
                dollars(input),
                dollars(output)
            )),
            Price::Unknown => {}
        }
        if let Some(tokens) = model.context_tokens {
            let thousands = u64::from(tokens) * 3 / 4000;
            facts.push(format!("holds about {thousands}k words"));
        }
        if model.tools == Some(false) {
            facts.push("cannot read files or act".to_owned());
        }
    }
    facts.join(&format!(" {sep} "))
}
