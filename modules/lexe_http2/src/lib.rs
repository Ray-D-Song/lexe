// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

mod client;
mod compat;
mod constants;
mod duplex;
mod headers;
mod server;
mod session;
mod stream;
mod timeout;
mod wire;

pub use server::{create_secure_server, create_server, Http2Module, Http2Server};

#[cfg(test)]
mod server_tests;
