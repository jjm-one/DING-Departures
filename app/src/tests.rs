// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

use super::*;

#[test]
fn routes_parse_from_the_hash() {
    assert_eq!(Route::parse(""), Route::Home);
    assert_eq!(Route::parse("#/"), Route::Home);
    assert_eq!(Route::parse("#/settings"), Route::Settings);
    assert_eq!(Route::parse("#/debug"), Route::Debug);
    assert_eq!(Route::parse("#/nowhere"), Route::Home);
}
