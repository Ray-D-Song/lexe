// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

#![allow(clippy::new_without_default)]
#![allow(clippy::inherent_to_string)]

pub mod builtins_inspect;
pub mod bytecode;
pub mod compiler;
mod compiler_common;
pub mod environment;
mod http;
pub mod libs;
pub mod modules;
mod security;
pub mod startup;
pub mod vm;

pub use lexe_modules::VERSION;

pub use rquickjs::*;
