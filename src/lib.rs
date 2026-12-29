//! cacheops: 不要なキャッシュ・生成物・古いログを見つけて Slack に削除を提案する。
//! 毎日の検出は読むだけで、消すのは人が `cacheops clean <番号> --execute` を実行したときだけ (ADR 0003)

pub mod config;
pub mod docker;
pub mod fsx;
pub mod pipeline;
pub mod refs;
pub mod scan;
pub mod slack;
pub mod store;
pub mod util;
