// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
// Keep the identity of the functions used by util.promisify.custom.
import { promises } from "node:stream";

export const { finished, pipeline } = promises;
export default promises;
