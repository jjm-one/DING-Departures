// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Building the pages' elements. Events are handled once for the whole
//! document (see `lib.rs`), so elements carry `data-action` attributes
//! instead of their own listeners.

use wasm_bindgen::JsCast;
use web_sys::{Document, Element, HtmlElement};

const SVG: &str = "http://www.w3.org/2000/svg";

pub fn window() -> web_sys::Window {
    web_sys::window().expect("a browser window")
}

pub fn document() -> Document {
    window().document().expect("a document")
}

pub fn by_id(id: &str) -> Option<Element> {
    document().get_element_by_id(id)
}

/// An element under construction.
pub struct E(pub Element);

impl E {
    pub fn new(tag: &str) -> Self {
        Self(document().create_element(tag).expect("an element"))
    }

    pub fn class(self, class: &str) -> Self {
        self.0.set_class_name(class);
        self
    }

    pub fn attr(self, name: &str, value: &str) -> Self {
        let _ = self.0.set_attribute(name, value);
        self
    }

    pub fn text(self, text: &str) -> Self {
        let _ = self.0.append_child(&document().create_text_node(text));
        self
    }

    pub fn child(self, child: impl Into<Element>) -> Self {
        let _ = self.0.append_child(&child.into());
        self
    }

    pub fn children(self, children: impl IntoIterator<Item = Element>) -> Self {
        for child in children {
            let _ = self.0.append_child(&child);
        }
        self
    }

    /// Adds `child` when there is one.
    pub fn maybe(self, child: Option<Element>) -> Self {
        match child {
            Some(child) => self.child(child),
            None => self,
        }
    }

    /// Sets the boolean attribute `name` when `set`.
    pub fn maybe_attr(self, set: bool, name: &str) -> Self {
        if set { self.attr(name, "") } else { self }
    }
}

impl From<E> for Element {
    fn from(element: E) -> Self {
        element.0
    }
}

/// A Material Symbols pictogram, sized and coloured by CSS.
pub fn icon(path: &str) -> Element {
    let document = document();
    let svg = document.create_element_ns(Some(SVG), "svg").expect("svg");
    let _ = svg.set_attribute("viewBox", "0 -960 960 960");
    let _ = svg.set_attribute("aria-hidden", "true");
    let _ = svg.set_attribute("class", "icon");
    let shape = document.create_element_ns(Some(SVG), "path").expect("path");
    let _ = shape.set_attribute("d", path);
    let _ = svg.append_child(&shape);
    svg
}

/// Replaces the content of `parent`.
pub fn replace(parent: &Element, children: impl IntoIterator<Item = Element>) {
    parent.set_text_content(None);
    for child in children {
        let _ = parent.append_child(&child);
    }
}

/// Sets an element's CSS custom property or style through the CSSOM, which
/// the content security policy allows (unlike `style` attributes).
pub fn style(element: &Element, property: &str, value: &str) {
    if let Some(element) = element.dyn_ref::<HtmlElement>() {
        let _ = element.style().set_property(property, value);
    }
}

/// The attribute `name` of the closest element from `target` up that has it.
pub fn closest_attr(target: &Element, name: &str) -> Option<(Element, String)> {
    let found = target.closest(&format!("[{name}]")).ok()??;
    let value = found.get_attribute(name)?;
    Some((found, value))
}
