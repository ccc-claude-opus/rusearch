use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use rusearch::build::MemIndex;
use rusearch::doc::read_jsonl;
use rusearch::engine::{QueryOptions, make_snippet, run_query};
use rusearch::index::Index;
use rusearch::render::{self, HitView, ResultsView};
use rusearch::score::{CorpusStats, FIELD_NAMES, NUM_FIELDS};
use rusearch::search::{Clause, IndexRead, MatchMode, Query, search_query};
use rusearch::segment::BodyMode;
use rusearch::tokenize::{Grams, tokenize};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "rusearch", version, about = "用 Rust 寫的通用搜尋引擎")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 搜尋索引（-i）或直接搜 JSONL 檔
    Search(SearchRaw),
    /// 從文件 JSONL 建索引
    Index {
        /// 文件 JSONL（`-` 是標準輸入）
        file: PathBuf,
        /// 索引目錄
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 內文存法：full（全文）、summary（開頭 300 字）、none（不存）
        #[arg(long, default_value = "full")]
        body: String,
        /// 中日韓泰等不分詞文字的 n 字切法：biend（預設）、unibi、uni、unibitri
        #[arg(long, default_value = "biend")]
        grams: String,
    },
    /// 文件數、詞數、大小
    Stats {
        /// 索引目錄
        #[arg(short = 'i', long = "index")]
        index: Option<PathBuf>,
        /// 文件 JSONL（沒有 -i 時）
        file: Option<PathBuf>,
    },
    /// 顯示分詞結果
    Tokenize {
        /// 顯示查詢會用的條件和片語
        #[arg(long)]
        query: bool,
        /// n 字切法
        #[arg(long, default_value = "biend")]
        grams: String,
        text: Vec<String>,
    },
}

/// `search` 的參數自己解析，因為查詢裡的 `-詞` 不是選項。
#[derive(Args)]
#[command(disable_help_flag = true)]
struct SearchRaw {
    /// [-i 索引 | 文件.jsonl] [-n 筆數] [--offset N] [--json] [--and | --or] 查詢…
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Default)]
struct SearchArgs {
    index: Option<PathBuf>,
    n: usize,
    offset: usize,
    json: bool,
    mode: MatchMode,
    /// 沒有 -i 時第一個是文件 JSONL，其餘是查詢
    args: Vec<String>,
}

const SEARCH_HELP: &str = "用法：rusearch search [-i 索引目錄 | 文件.jsonl] [選項] 查詢…
選項：
  -i 目錄        索引目錄（沒有時第一個參數是文件 JSONL）
  -n 筆數        回傳幾筆（預設 10）
  --offset N     從第幾筆開始
  --json         輸出 JSON
  --and          每個詞都要有，不放寬
  --or           有任一個詞就算
  --             之後都當查詢";

fn parse_search(raw: Vec<String>) -> Result<SearchArgs> {
    let mut a = SearchArgs {
        n: 10,
        ..Default::default()
    };
    let mut it = raw.into_iter();
    let mut rest_is_query = false;
    let (mut and, mut or) = (false, false);
    while let Some(x) = it.next() {
        if rest_is_query {
            a.args.push(x);
            continue;
        }
        let mut val = |name: &str| {
            it.next()
                .ok_or_else(|| anyhow::anyhow!("{name} 後面要有值"))
        };
        match x.as_str() {
            "--" => rest_is_query = true,
            "-h" | "--help" => {
                println!("{SEARCH_HELP}");
                std::process::exit(0);
            }
            "-i" | "--index" => a.index = Some(PathBuf::from(val("-i")?)),
            "-n" => a.n = val("-n")?.parse()?,
            "--offset" => a.offset = val("--offset")?.parse()?,
            "--json" => a.json = true,
            "--and" => and = true,
            "--or" => or = true,
            _ if x.starts_with("--") => bail!("不認得的選項 {x}\n{SEARCH_HELP}"),
            _ => a.args.push(x),
        }
    }
    a.mode = match (and, or) {
        (true, true) => bail!("--and 和 --or 只能選一個"),
        (true, false) => MatchMode::And,
        (false, true) => MatchMode::Or,
        _ => MatchMode::Auto,
    };
    Ok(a)
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("錯誤：{e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Search(a) => cmd_search(parse_search(a.args)?),
        Cmd::Index {
            file,
            out,
            body,
            grams,
        } => cmd_index(file, out, BodyMode::parse(&body)?, parse_grams(&grams)?),
        Cmd::Stats { index, file } => cmd_stats(index, file),
        Cmd::Tokenize { query, grams, text } => {
            let t = text.join(" ");
            let g = parse_grams(&grams)?;
            if query {
                let q = Query::parse(&t, g);
                let cl: Vec<String> = q
                    .clauses
                    .iter()
                    .map(|c| match c {
                        Clause::Term(t) => t.clone(),
                        Clause::Prefix(p) => format!("{p}*"),
                    })
                    .collect();
                println!("{}", cl.join(" | "));
                for ph in &q.phrases {
                    let v: Vec<String> = ph.iter().map(|(t, p)| format!("{t}@{p}")).collect();
                    println!("片語：{}", v.join(" "));
                }
            } else {
                println!("{}", tokenize(&t, g).join(" | "));
            }
            Ok(())
        }
    }
}

fn print_results(r: &ResultsView, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(r)?);
    } else {
        print!("{}", render::text(r));
    }
    Ok(())
}

fn cmd_search(a: SearchArgs) -> Result<()> {
    let opts = QueryOptions {
        n: a.n,
        offset: a.offset,
        mode: a.mode,
    };
    if let Some(dir) = &a.index {
        if a.args.is_empty() {
            bail!("沒有查詢");
        }
        let query = a.args.join(" ");
        let idx = Index::open(dir)?;
        let r = run_query(&idx, &query, &opts)?;
        return print_results(&r, a.json);
    }
    let Some((file, q)) = a.args.split_first() else {
        bail!("{SEARCH_HELP}")
    };
    if q.is_empty() {
        bail!("沒有查詢");
    }
    let query = q.join(" ");
    let docs = read_jsonl(&PathBuf::from(file))?;
    let t0 = Instant::now();
    let idx = MemIndex::build(&docs);
    let q = Query::parse(&query, idx.grams);
    let terms = &q.pieces;
    let out = search_query(&idx, &q, opts.mode, opts.offset, opts.n);
    let hits: Vec<HitView> = out
        .hits
        .iter()
        .map(|h| {
            let d = &docs[h.doc as usize];
            HitView::new(d, h.score, make_snippet(d, terms))
        })
        .collect();
    let r = ResultsView {
        query,
        total: out.total,
        relaxed: out.relaxed,
        offset: opts.offset,
        count: hits.len(),
        took_ms: t0.elapsed().as_secs_f64() * 1000.0,
        hits,
    };
    print_results(&r, a.json)
}

fn parse_grams(s: &str) -> Result<Grams> {
    Grams::parse(s).ok_or_else(|| anyhow::anyhow!("不認得的 n 字切法：{s}（可用 biend、unibi、uni、unibitri）"))
}

fn cmd_index(file: PathBuf, out: PathBuf, body: BodyMode, grams: Grams) -> Result<()> {
    let t0 = Instant::now();
    let docs = read_jsonl(&file)?;
    let t1 = Instant::now();
    let idx = Index::create_with(&out, &docs, body, grams)?;
    let t2 = Instant::now();
    eprintln!(
        "{} 份文件，讀檔 {:.2} 秒，建索引 {:.2} 秒，索引 {}",
        docs.len(),
        (t1 - t0).as_secs_f64(),
        (t2 - t1).as_secs_f64(),
        human_bytes(idx.disk_bytes())
    );
    Ok(())
}

fn human_bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn print_corpus(s: &CorpusStats) {
    println!("文件數：{}", s.num_docs);
    let avg = s.avg_len();
    for f in 0..NUM_FIELDS {
        println!(
            "{} 總長 {}，平均 {:.1}",
            FIELD_NAMES[f], s.total_len[f], avg[f]
        );
    }
}

fn cmd_stats(index: Option<PathBuf>, file: Option<PathBuf>) -> Result<()> {
    if let Some(dir) = index {
        let idx = Index::open(&dir)?;
        print_corpus(&idx.stats());
        println!("分段數：{}", idx.segments.len());
        println!("詞數：{:?}", idx.num_terms());
        println!("內文存法：{}", idx.body_mode().name());
        println!("n 字切法：{}", idx.grams().name());
        println!("索引大小：{}", human_bytes(idx.disk_bytes()));
        return Ok(());
    }
    let Some(file) = file else {
        bail!("要給 -i 索引目錄或文件 JSONL")
    };
    let docs = read_jsonl(&file)?;
    let idx = MemIndex::build(&docs);
    print_corpus(&idx.stats);
    println!("詞數：{}", idx.num_terms());
    Ok(())
}
