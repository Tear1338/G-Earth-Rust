//! Rust implementation of the EVA_WIRE packet core. See docs/PARITY.md for scope.
#![forbid(unsafe_code)]
pub mod admin_service;
pub mod attachment;
#[cfg(feature = "web")]
pub mod classic_js;
#[cfg(feature = "web")]
pub mod classic_js_asar;
#[cfg(feature = "web")]
mod classic_js_room;
#[cfg(feature = "web")]
mod classic_js_table;
pub mod connection;
pub mod crypto;
pub mod encoding;
pub mod expression;
pub mod extension;
pub mod extension_host;
pub mod extension_store;
pub mod flash;
pub mod gpython;
pub mod i18n;
pub mod injection;
mod java_character_names;
mod java_regex_properties;
pub mod java_runtime;
mod java_unicode_names;
pub mod logger_display;
pub mod logger_filter;
mod maven_version;
pub mod packet;
pub mod packet_info;
pub mod packet_safety;
pub mod packet_tools;
pub mod parsers;
mod raw_ip_lease;
pub mod reconnect;
pub mod relay;
pub mod rules;
#[cfg(feature = "web")]
pub mod rustbbo;
pub mod schedule_file;
pub mod scheduler;
pub mod settings;
pub mod shockwave;
pub mod socks;
mod socks_http;
pub mod structure_prediction;
pub mod update_checker;
#[cfg(feature = "web")]
pub mod web_ca;
#[cfg(feature = "web")]
pub mod web_proxy;
#[cfg(feature = "web")]
mod web_socks;

#[cfg(feature = "web")]
pub mod nitro;

#[cfg(feature = "web")]
pub mod nitro_assets;

#[cfg(feature = "web")]
pub mod nitro_city;

#[cfg(feature = "web")]
pub mod unity_server;
#[cfg(feature = "web")]
pub mod unity_wasm;

#[cfg(feature = "web")]
pub mod unity_assets;
#[cfg(feature = "web")]
pub mod unity_connection;
