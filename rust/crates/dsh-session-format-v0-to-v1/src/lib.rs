//! Port of `packages/session/session-format-v0-to-v1`: the frozen released payload rules
//! ([`payload`]), the V0 payload inventory ([`dispositions`]), header and payload admission
//! ([`validation`]), the released V0 and V1 physical codec ([`codec`]), the V0 → V1 stage
//! ([`migration`]), and the released artifact relationship checks ([`relationships`]).

pub mod codec;
pub mod dispositions;
pub mod migration;
pub mod payload;
pub mod relationships;
pub mod validation;
