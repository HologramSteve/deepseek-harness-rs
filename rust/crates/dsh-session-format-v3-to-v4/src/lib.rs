//! Native V4 row admission rules.
//!
//! Port of `packages/session/session-format-v3-to-v4`. Rules decode only the fields they inspect
//! from a row's raw `data` JSON; unread values are skipped without being materialized.
//!
//! Ported for current-generation reads: physical row admission (`codec.ts`, `developer.ts`,
//! `message-sources.ts`, `retired-syntax.ts`, `system-message.ts`, `tool-role.ts`,
//! `fork-result.ts`), and the generation-wide checks of `validation.ts` and `relationships.ts`
//! (inherited cut, message sources, delivery markers, catalog facts, lifecycle). [`migration`]
//! holds the V3 → V4 stage and [`facts`] the child catalog evidence it completes a parent
//! catalog from.

pub mod admission;
pub mod developer;
pub mod facts;
pub mod migration;
pub mod relationships;
mod view;

pub use dsh_session::json;

pub use admission::{assert_v4_message_sources, assert_v4_row_admission, decode_seq_ranges, native_catalog_fact, RowFields};
pub use developer::assert_v4_developer_data;
pub use relationships::assert_released_v4_relationships;

pub use dsh_session::format_error::SessionFormatError;
