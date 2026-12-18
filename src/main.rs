use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use rusearch::build::MemIndex;
use rusearch::doc::{Doc, read_jsonl};
use rusearch::render::{self, HitView, ResultsView};
use rusearch::score::NUM_FIELDS;
use rusearch::search::{MatchMode, search_terms};
use rusearch::snippet::{SNIPPET_CHARS, snippet};
use rusearch::tokenize::{tokenize, tokenize_query};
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
    /// 搜尋（直接搜 JSONL 檔）
    Search(SearchRaw),
    /// 文件數、詞數、平均長度
    Stats {
        /// 文件 JSONL
        file: PathBuf,
    },
    /// 顯示分詞結果
    Tokenize {
        /// 用查詢模式（中文只切雙字）
        #[arg(long)]
        query: bool,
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
    and: bool,
    or: bool,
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
            "--and" => a.and = true,
            "--or" => a.or = true,
            _ if x.starts_with("--") => bail!("不認得的選項 {x}\n{SEARCH_HELP}"),
            _ => a.args.push(x),
        }
    }
    if a.and && a.or {
        bail!("--and 和 --or 只能選一個");
    }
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
        Cmd::Stats { file } => {
            let docs = read_jsonl(&file)?;
            let idx = MemIndex::build(&docs);
            print_stats(&idx);
            Ok(())
        }
        Cmd::Tokenize { query, text } => {
            let t = text.join(" ");
            let toks = if query {
                tokenize_query(&t)
            } else {
                tokenize(&t)
            };
            println!("{}", toks.join(" | "));
            Ok(())
        }
    }
}

fn mode(a: &SearchArgs) -> MatchMode {
    if a.and {
        MatchMode::And
    } else if a.or {
        MatchMode::Or
    } else {
        MatchMode::Auto
    }
}

fn cmd_search(a: SearchArgs) -> Result<()> {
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
    let terms = tokenize_query(&query);
    let out = search_terms(&idx, &terms, mode(&a), a.offset, a.n);
    let hits = out
        .hits
        .iter()
        .map(|h| view(&docs[h.doc as usize], h.score, &terms))
        .collect::<Vec<_>>();
    let r = ResultsView {
        query,
        total: out.total,
        relaxed: out.relaxed,
        offset: a.offset,
        count: hits.len(),
        took_ms: t0.elapsed().as_secs_f64() * 1000.0,
        hits,
    };
    if a.json {
        println!("{}", serde_json::to_string(&r)?);
    } else {
        print!("{}", render::text(&r));
    }
    Ok(())
}

fn view(d: &Doc, score: f32, terms: &[String]) -> HitView {
    HitView::new(d, score, snippet(&d.body, terms, SNIPPET_CHARS))
}

fn print_stats(idx: &MemIndex) {
    let s = idx.stats;
    println!("文件數：{}", s.num_docs);
    println!("詞數：{}", idx.num_terms());
    let avg = s.avg_len();
    for f in 0..NUM_FIELDS {
        println!(
            "{} 總長 {}，平均 {:.1}",
            rusearch::score::FIELD_NAMES[f],
            s.total_len[f],
            avg[f]
        );
    }
}
