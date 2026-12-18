//! 建索引、加文件、刪文件、合併分段。

use crate::analyzer;
use crate::doc::Doc;
use crate::schema::{
    BodyMode, Fields, IndexInfo, META_FAST_MAX_CHARS, SUMMARY_CHARS, build_schema, site_of,
};
use crate::snippet::prefix_chars;
use crate::tokenize::Grams;
use anyhow::{Result, bail};
use std::collections::{BTreeMap, HashSet};
use tantivy::directory::Directory;
use tantivy::schema::OwnedValue;
use tantivy::{Index, IndexSettings, IndexWriter, TantivyDocument, Term};

/// 建索引時的記憶體上限（所有執行緒合計）。
pub const DEFAULT_HEAP: usize = 512 << 20;

pub struct Writer {
    pub index: Index,
    pub fields: Fields,
    pub info: IndexInfo,
    w: IndexWriter,
    /// 這次寫入加過的 id；同一個 id 再出現時先刪掉前一份
    seen: HashSet<String>,
    /// 開的是已經有文件的索引：每份文件都先刪同 id 的舊文件
    upsert: bool,
    pub added: u64,
    pub deleted: u64,
}

impl Writer {
    /// 在空的 Directory 建新索引。
    pub fn create<D: Directory>(
        dir: D,
        grams: Grams,
        body: BodyMode,
        heap: usize,
    ) -> Result<Writer> {
        let index = Index::create(dir, build_schema(), IndexSettings::default())?;
        Writer::with_index(index, IndexInfo::new(grams, body), false, heap)
    }

    /// 開已有的索引來加、刪文件。
    pub fn open_index(index: Index, heap: usize) -> Result<Writer> {
        let metas = index.load_metas()?;
        let info = IndexInfo::from_payload(metas.payload.as_deref())?;
        Writer::with_index(index, info, true, heap)
    }

    fn with_index(index: Index, info: IndexInfo, upsert: bool, heap: usize) -> Result<Writer> {
        analyzer::register(&index, info.grams);
        let fields = Fields::from_schema(&index.schema())?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        // 每條執行緒至少要 15 MB
        let threads = threads.min((heap / (20 << 20)).max(1));
        let w = index.writer_with_num_threads(threads, heap.max(threads * (20 << 20)))?;
        Ok(Writer {
            index,
            fields,
            info,
            w,
            seen: HashSet::new(),
            upsert,
            added: 0,
            deleted: 0,
        })
    }

    /// 加一份文件；同 id 的舊文件作廢。
    pub fn add(&mut self, d: &Doc) -> Result<()> {
        if d.id.is_empty() {
            bail!("文件沒有 id");
        }
        if self.upsert || !self.seen.insert(d.id.clone()) {
            self.w
                .delete_term(Term::from_field_text(self.fields.id, &d.id));
        }
        self.w.add_document(self.to_tantivy(d))?;
        self.added += 1;
        Ok(())
    }

    /// 刪掉這個 id 的文件。
    pub fn delete(&mut self, id: &str) {
        self.w
            .delete_term(Term::from_field_text(self.fields.id, id));
        self.deleted += 1;
    }

    fn to_tantivy(&self, d: &Doc) -> TantivyDocument {
        let f = &self.fields;
        let mut td = TantivyDocument::default();
        td.add_text(f.id, &d.id);
        if !d.url.is_empty() {
            td.add_text(f.url, &d.url);
            if let Some(site) = site_of(&d.url) {
                td.add_text(f.site, &site);
            }
        }
        td.add_text(f.title, &d.title);
        if !d.tags.is_empty() {
            td.add_text(f.tags, d.tags_text());
            for t in &d.tags {
                td.add_text(f.tag, t);
                td.add_text(f.tagk, crate::tokenize::normalize(t).trim());
            }
        }
        td.add_text(f.body, &d.body);
        match self.info.body {
            BodyMode::Full if !d.body.is_empty() => td.add_text(f.text, &d.body),
            BodyMode::Summary if !d.body.is_empty() => {
                td.add_text(f.text, prefix_chars(&d.body, SUMMARY_CHARS))
            }
            _ => {}
        }
        if !d.meta.is_empty() {
            let m: BTreeMap<String, OwnedValue> = d
                .meta
                .iter()
                .map(|(k, v)| (k.clone(), OwnedValue::from(v.clone())))
                .collect();
            td.add_object(f.meta, m);
            let fast: BTreeMap<String, OwnedValue> = d
                .meta
                .iter()
                .filter(|(k, _)| !k.contains('.'))
                .filter_map(|(k, v)| {
                    let v = match v {
                        serde_json::Value::Number(_) | serde_json::Value::Bool(_) => {
                            OwnedValue::from(v.clone())
                        }
                        serde_json::Value::String(s)
                            if s.chars().count() <= META_FAST_MAX_CHARS =>
                        {
                            OwnedValue::Str(s.to_lowercase())
                        }
                        _ => return None,
                    };
                    Some((k.clone(), v))
                })
                .collect();
            if !fast.is_empty() {
                td.add_object(f.metaf, fast);
            }
        }
        td
    }

    /// 寫進磁碟；設定一起存。
    pub fn commit(&mut self) -> Result<()> {
        let mut pc = self.w.prepare_commit()?;
        pc.set_payload(&self.info.to_payload());
        pc.commit()?;
        self.seen.clear();
        self.upsert = true;
        Ok(())
    }

    /// 把所有分段合併成一個（搜尋較快、wasm 載入較省）。
    pub fn merge_all(&mut self) -> Result<()> {
        let ids = self.index.searchable_segment_ids()?;
        if ids.len() > 1 {
            self.w.merge(&ids).wait()?;
        }
        Ok(())
    }

    /// 等背景合併做完，關掉寫入器。
    pub fn finish(self) -> Result<Index> {
        self.w.wait_merging_threads()?;
        Ok(self.index)
    }
}
