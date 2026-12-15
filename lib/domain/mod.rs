pub mod admin;
pub mod annotations;
pub mod app_releases;
pub mod apple_releases;
pub mod attempts;
pub mod auth;
pub mod authoring;
pub mod catalog;
pub mod certificates;
pub mod cleanup;
pub mod estimates;
pub mod generation_visuals;
pub mod generations;
pub mod guardrail;
pub mod lifecycle;
pub mod provenance;
pub mod question_projection;
pub mod quotas;
pub mod security;
pub mod semantic_search;
pub mod studies;

use crate::{
    core::Settings,
    dal::{Store, scanner::SignatureState},
};

#[derive(Clone)]
pub struct App {
    pub store: Store,
    pub settings: Settings,
    pub quotas: quotas::QuotaCache,
    pub signatures: SignatureState,
}
