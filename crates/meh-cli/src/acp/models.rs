//! The model and effort selectors offered to ACP clients, across every enabled provider.
use super::super::{Adapter, AppConfig};
use agent_client_protocol::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectGroup,
    SessionConfigSelectOption,
};
use meh_core::ProviderConfig;
use std::sync::{mpsc, Mutex};
use std::time::Duration;

/// How long session setup waits for providers to list their models before falling back to
/// the built-in catalog for the slow ones.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);

/// Most model choices offered to a client. T3 Code keeps only the first 256 entries of a
/// model list, so one large catalog (OpenRouter lists 300+) must not crowd out the others.
pub(super) const MODEL_OPTION_BUDGET: usize = 200;

/// One selectable model of an enabled provider.
#[derive(Clone)]
pub(super) struct ModelEntry {
    pub provider_id: String,
    pub info: meh_core::ModelInfo,
}

/// Split `budget` across lists of the given sizes: equal shares first, then whatever small
/// lists leave unused goes to the larger ones.
fn allocate(sizes: &[usize], budget: usize) -> Vec<usize> {
    let mut granted = vec![0; sizes.len()];
    let mut remaining = budget;
    loop {
        let open: Vec<usize> = (0..sizes.len())
            .filter(|&i| granted[i] < sizes[i])
            .collect();
        if open.is_empty() || remaining == 0 {
            return granted;
        }
        let share = (remaining / open.len()).max(1);
        for i in open {
            let add = share.min(sizes[i] - granted[i]).min(remaining);
            granted[i] += add;
            remaining -= add;
            if remaining == 0 {
                break;
            }
        }
    }
}

/// Provider-grouped model options within [`MODEL_OPTION_BUDGET`]. Every provider keeps a
/// fair share; inside a provider the current model, the provider default, and catalog-known
/// models come first. The current model is always offered.
pub(super) fn model_groups(
    entries: &[ModelEntry],
    providers: &[(String, String, Option<String>)],
    current_provider: &str,
    current_model: &str,
) -> Vec<SessionConfigSelectGroup> {
    let mut lists: Vec<(&str, &str, Vec<&meh_core::ModelInfo>)> = Vec::new();
    for (id, name, default_model) in providers {
        let mut models: Vec<&meh_core::ModelInfo> = Vec::new();
        for entry in entries.iter().filter(|e| &e.provider_id == id) {
            if !models.iter().any(|m| m.id == entry.info.id) {
                models.push(&entry.info);
            }
        }
        let rank = |info: &meh_core::ModelInfo| {
            if id == current_provider && info.id == current_model {
                0
            } else if default_model.as_deref() == Some(info.id.as_str()) {
                1
            } else if info.display_name.is_some() {
                2
            } else {
                3
            }
        };
        models.sort_by_key(|info| rank(info));
        lists.push((id, name, models));
    }
    let sizes: Vec<usize> = lists.iter().map(|(_, _, models)| models.len()).collect();
    let granted = allocate(&sizes, MODEL_OPTION_BUDGET);
    lists
        .into_iter()
        .zip(granted)
        .filter(|(_, count)| *count > 0)
        .map(|((id, name, models), count)| {
            let options = models
                .into_iter()
                .take(count)
                .map(|info| model_option(id, name, info))
                .collect();
            SessionConfigSelectGroup::new(id.to_string(), name.to_string(), options)
        })
        .collect()
}

fn model_option(
    provider_id: &str,
    provider_name: &str,
    info: &meh_core::ModelInfo,
) -> SessionConfigSelectOption {
    let value = meh_core::format_model_ref(provider_id, &info.id);
    // Clients that flatten groups (T3 Code) still need to tell providers apart.
    let label = format!(
        "{} ({provider_name})",
        info.display_name.as_deref().unwrap_or(&info.id)
    );
    let mut details = vec![value.clone()];
    if let Some(ctx) = info.context_window {
        details.push(format!("{} ctx", meh_core::format_context_window(ctx)));
    }
    if let Some(pricing) = info.pricing {
        details.push(pricing.compact_label());
    }
    if let Some(summary) = info.summary.as_deref() {
        details.push(summary.to_string());
    }
    SessionConfigSelectOption::new(value, label).description(details.join(" · "))
}

/// Models of every enabled provider, discovered once per process.
pub(super) struct ModelCatalog {
    cached: Mutex<Option<Vec<ModelEntry>>>,
}

impl ModelCatalog {
    pub fn new() -> Self {
        Self {
            cached: Mutex::new(None),
        }
    }

    /// Models of every enabled provider, listed in parallel. A provider that does not answer
    /// within [`DISCOVERY_TIMEOUT`] (or fails) contributes its built-in catalog.
    pub fn entries(&self, config: &AppConfig) -> Vec<ModelEntry> {
        let mut cached = match self.cached.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(entries) = cached.as_ref() {
            return entries.clone();
        }
        let providers: Vec<ProviderConfig> = config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .cloned()
            .collect();
        let (tx, rx) = mpsc::channel();
        for (index, provider) in providers.iter().cloned().enumerate() {
            let tx = tx.clone();
            // Detached: a hung endpoint must not hold up session creation.
            std::thread::spawn(move || {
                // An ACP agent only offers its configured model, and building its adapter
                // would start the agent process.
                let listed = (provider.kind != meh_core::ProviderKind::AcpAgent)
                    .then(|| Adapter::new(provider).ok())
                    .flatten()
                    .and_then(|adapter| adapter.adapter().list_models().ok())
                    .filter(|list| !list.is_empty());
                let _ = tx.send((index, listed));
            });
        }
        drop(tx);
        let mut listed: Vec<Option<Vec<meh_core::ModelInfo>>> = vec![None; providers.len()];
        let deadline = std::time::Instant::now() + DISCOVERY_TIMEOUT;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok((index, models)) => listed[index] = models,
                Err(_) => break,
            }
        }
        let mut entries = Vec::new();
        for (provider, listed) in providers.iter().zip(listed) {
            // Only what the provider reports. An ACP agent is not started just to list
            // models, so its own configured model is all there is.
            let models: Vec<meh_core::ModelInfo> = match listed {
                Some(list) => list.into_iter().map(meh_core::enrich_model_info).collect(),
                None if provider.kind == meh_core::ProviderKind::AcpAgent => provider
                    .default_model
                    .iter()
                    .map(meh_core::model_info)
                    .collect(),
                None => Vec::new(),
            };
            entries.extend(models.into_iter().map(|info| ModelEntry {
                provider_id: provider.id.clone(),
                info,
            }));
        }
        *cached = Some(entries.clone());
        entries
    }

    /// Context window of `model` on `provider`, when known.
    pub fn context_window(&self, config: &AppConfig, provider: &str, model: &str) -> Option<u64> {
        self.entries(config)
            .into_iter()
            .find(|e| e.provider_id == provider && e.info.id == model)
            .and_then(|e| e.info.context_window)
            .or_else(|| meh_core::model_info(model).context_window)
            .map(u64::from)
    }

    /// The `model` and `effort` selectors with the given current values.
    pub fn config_options(
        &self,
        config: &AppConfig,
        provider: &str,
        model: &str,
        effort: meh_core::ReasoningEffort,
    ) -> Vec<SessionConfigOption> {
        let entries = self.entries(config);
        let providers: Vec<(String, String, Option<String>)> = config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| {
                (
                    p.id.clone(),
                    p.display_name.clone(),
                    p.default_model.clone(),
                )
            })
            .collect();
        let groups = model_groups(&entries, &providers, provider, model);
        if groups.is_empty() {
            return Vec::new();
        }
        let effort_options: Vec<SessionConfigSelectOption> = meh_core::ReasoningEffort::ALL
            .iter()
            .map(|e| {
                SessionConfigSelectOption::new(e.canonical_name(), e.display_name())
                    .description(e.description())
            })
            .collect();
        vec![
            SessionConfigOption::select(
                "model",
                "Model",
                meh_core::format_model_ref(provider, model),
                groups,
            )
            .category(SessionConfigOptionCategory::Model)
            .description("Provider and model routed by Meow Harness"),
            SessionConfigOption::select(
                "effort",
                "Effort",
                effort.canonical_name(),
                effort_options,
            )
            .category(SessionConfigOptionCategory::ThoughtLevel)
            .description("Reasoning / thinking effort level"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(provider: &str, id: &str, known: bool) -> ModelEntry {
        let mut info = meh_core::model_info(id);
        info.display_name = known.then(|| format!("Known {id}"));
        ModelEntry {
            provider_id: provider.into(),
            info,
        }
    }

    #[test]
    fn allocation_is_fair_and_reuses_leftover_budget() {
        assert_eq!(allocate(&[300, 2, 5], 200), vec![193, 2, 5]);
        assert_eq!(allocate(&[300, 300], 200), vec![100, 100]);
        assert_eq!(allocate(&[1, 1], 200), vec![1, 1]);
        assert_eq!(allocate(&[], 200), Vec::<usize>::new());
        assert_eq!(allocate(&[5, 5, 5], 2), vec![1, 1, 0]);
    }

    #[test]
    fn huge_catalog_cannot_hide_other_providers() {
        let mut entries: Vec<ModelEntry> = (0..400)
            .map(|n| entry("openrouter", &format!("vendor/model-{n:03}"), n == 399))
            .collect();
        entries.push(entry("local", "qwen", false));
        entries.push(entry("logfare", "a", false));
        let providers = vec![
            (
                "openrouter".into(),
                "OpenRouter".into(),
                Some("vendor/model-200".into()),
            ),
            ("local".into(), "Local".into(), None),
            ("logfare".into(), "Logfare".into(), None),
        ];
        let groups = model_groups(&entries, &providers, "local", "qwen");
        let names: Vec<_> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["OpenRouter", "Local", "Logfare"]);
        let total: usize = groups.iter().map(|g| g.options.len()).sum();
        assert_eq!(total, MODEL_OPTION_BUDGET);
        let router = &groups[0].options;
        // The provider default leads, then catalog-known models, then the rest in API order.
        assert_eq!(router[0].value.to_string(), "openrouter:vendor/model-200");
        assert_eq!(router[1].value.to_string(), "openrouter:vendor/model-399");
        assert_eq!(router[1].name, "Known vendor/model-399 (OpenRouter)");
        assert_eq!(groups[1].options[0].value.to_string(), "local:qwen");
    }
}
