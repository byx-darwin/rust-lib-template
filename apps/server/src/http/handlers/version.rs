//! Report the configured deployment version.

use std::future::{Ready, ready};

use crate::deployment::Deployment;

pub(crate) fn show() -> Ready<String> {
    ready(laravel::config().section::<Deployment>().version.clone())
}
