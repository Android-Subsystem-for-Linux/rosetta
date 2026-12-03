//! 真实内核拒绝与线程范围；不用 cBPF 镜像解释器代替安装效果。
mod calls;
mod fixture;
mod lifecycle;

use crate::runtime::filter as execution_filter;
use calls::Call;
use fixture::Fixture;
use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
