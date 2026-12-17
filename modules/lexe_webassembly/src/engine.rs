// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Per-realm `wasmz::Engine` construction.

/// Creates a fresh [`wasmz::Engine`] for a realm.
pub fn new_engine() -> wasmz::Result<wasmz::Engine> {
    wasmz::Engine::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_engine_cleanly() {
        assert!(new_engine().is_ok());
    }
}
