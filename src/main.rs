use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use rusearch::doc::Doc;
use rusearch::doc::{for_each_doc, read_jsonl};
use rusearch::fetch;
use rusearch::filter::DocFilter;
use rusearch::render::{self, ResultsView};
use rusearch::tokenize::{Grams, tokenize};
use rusearch::util::human_bytes;
use rusearch::writer::DEFAULT_HEAP;
use rusearch::{BodyMode, Engine, MatchMode, Query, SearchOptions, Writer, dir_bytes};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tantivy_dir::ram;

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
        /// 文件 JSONL，可以多個（`-` 是標準輸入）；同一個 id 以後面的為準
        files: Vec<PathBuf>,
        /// 索引目錄
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 加進已有的索引（同 id 取代），不重建；索引不存在時就新建
        #[arg(long)]
        add: bool,
        /// 先刪掉這個檔案列的 id（一行一個，`refresh --deleted` 的輸出），要配 --add
        #[arg(long)]
        delete_file: Option<PathBuf>,
        /// 內文存法：full（全文，預設）、summary（開頭 300 字）、none（不存）
        #[arg(long)]
        body: Option<String>,
        /// 中日韓泰等不分詞文字的 n 字切法：biend（預設）、unibi、uni、unibitri
        #[arg(long)]
        grams: Option<String>,
        /// 建索引的記憶體上限（MB）
        #[arg(long, default_value_t = DEFAULT_HEAP >> 20)]
        heap_mb: usize,
        /// 過濾條件檔，不符合的文件不收
        #[arg(long)]
        filter: Option<PathBuf>,
    },
    /// 從索引刪文件
    Delete {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        /// 要刪的 id（網頁的 id 就是網址）
        ids: Vec<String>,
        /// 從檔案讀 id，一行一個
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// 把索引的分段合併成一個
    Compact {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
    },
    /// 用 ETag / Last-Modified 重新檢查爬過的頁面，輸出有變的，列出不見的
    Refresh {
        /// 爬蟲產生的文件 JSONL，可以多個
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// 有變的文件（新內容）
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 不見了的 id，一行一個（給 index --delete-file）
        #[arg(long)]
        deleted: Option<PathBuf>,
        /// 同時檢查幾個網站
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
        /// 同一網站兩個請求的間隔（毫秒）
        #[arg(long, default_value_t = 1000)]
        delay_ms: u64,
        #[arg(long, default_value_t = 20)]
        timeout: u64,
        /// robots.txt 用的名稱，也是 User-Agent 的開頭
        #[arg(long, default_value = "rusearch")]
        user_agent: String,
        /// 不看 robots.txt
        #[arg(long)]
        ignore_robots: bool,
        /// 不印每頁的結果
        #[arg(long)]
        quiet: bool,
    },
    /// 用過濾條件篩選文件 JSONL
    Filter {
        /// 過濾條件檔（條件本身，或含 filter 的爬蟲設定檔）
        config: PathBuf,
        /// 文件 JSONL，可以多個
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// 留下的文件
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 印出每份不收的文件和原因
        #[arg(long)]
        verbose: bool,
    },
    /// 文件數、詞數、大小
    Stats {
        /// 索引目錄
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        /// 輸出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 用 id 取一份文件（JSON）
    Get {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        id: String,
    },
    /// 匯出搜尋結果（leansearch-export/1 JSONL，給 rupm 之類的網站）
    Export {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        /// 輸出檔（預設標準輸出）
        #[arg(short = 'o', long = "out")]
        out: Option<PathBuf>,
        /// 最多幾筆
        #[arg(long, default_value_t = 100_000)]
        max: usize,
        /// meta 數字欄位加權：`stars`、`stars=0.3,forks=0.1`，可以多次
        #[arg(long)]
        boost: Vec<String>,
        /// 查詢（空白就是全部）
        query: Vec<String>,
    },
    /// 把索引打包成一個檔案（給 rucloud 網站）
    Pack {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
    },
    /// 抓一個網頁，顯示標題、內文和連結
    Fetch {
        url: String,
        /// 列出連結
        #[arg(long)]
        links: bool,
        /// 輸出文件 JSON（一行，可以直接接到 index）
        #[arg(long)]
        json: bool,
        /// 逾時秒數
        #[arg(long, default_value_t = 20)]
        timeout: u64,
    },
    /// 照設定檔爬網站，文件附加到 JSONL
    Crawl {
        /// 爬蟲設定檔（JSON）
        config: PathBuf,
        /// 輸出的文件 JSONL（附加）
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 狀態檔：有的話接著爬，爬的時候定期存
        #[arg(long)]
        state: Option<PathBuf>,
        /// 蓋過設定檔的 maxPages
        #[arg(long)]
        max_pages: Option<usize>,
        /// 蓋過設定檔的 concurrency
        #[arg(long)]
        concurrency: Option<usize>,
        /// 不印每頁的訊息
        #[arg(long)]
        quiet: bool,
    },
    /// 用 GitHub 搜尋 API 收 repo（README、topics、星數），文件附加到 JSONL
    Github {
        /// GitHub 設定檔（JSON）
        config: PathBuf,
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
        /// 狀態檔：有的話接著做，每頁存一次
        #[arg(long)]
        state: Option<PathBuf>,
        /// 蓋過設定檔的 maxRepos
        #[arg(long)]
        max_repos: Option<usize>,
        /// 蓋過設定檔的 query
        #[arg(long)]
        query: Option<String>,
        /// 只收這天（YYYY-MM-DD）以後有 push 的 repo
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        quiet: bool,
    },
    /// 把本機 HTML 檔轉成文件
    Extract {
        file: PathBuf,
        /// 頁面網址（解相對連結用）
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        links: bool,
        #[arg(long)]
        json: bool,
    },
    /// 量查詢速度：每個查詢跑多輪，印平均／p50／p95／最慢（毫秒）
    Bench {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        /// 每個查詢跑幾輪（不含暖身）
        #[arg(long, default_value_t = 20)]
        rounds: usize,
        /// 暖身幾輪（不計時）
        #[arg(long, default_value_t = 3)]
        warmup: usize,
        /// 每個查詢回幾筆
        #[arg(short = 'n', default_value_t = 10)]
        n: usize,
        /// meta 數字欄位加權，同 search --boost
        #[arg(long)]
        boost: Vec<String>,
        /// 輸出 JSON
        #[arg(long)]
        json: bool,
        /// 查詢（一個參數一個查詢，要用引號包）；沒給時用內建的混合查詢組
        queries: Vec<String>,
    },
    /// 顯示分詞結果
    Tokenize {
        /// 顯示查詢會用的條件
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
    boost: Vec<(String, f32)>,
    /// 沒有 -i 時第一個是文件 JSONL，其餘是查詢
    args: Vec<String>,
}

const SEARCH_HELP: &str = r#"用法：rusearch search [-i 索引目錄 | 文件.jsonl] [選項] 查詢…
選項：
  -i 目錄        索引目錄（沒有時第一個參數是文件 JSONL）
  -n 筆數        回傳幾筆（預設 10）
  --offset N     從第幾筆開始
  --json         輸出 JSON
  --and          每個詞都要有，不放寬
  --or           有任一個詞就算
  --boost 欄位[=權重]  meta 數字欄位加權（分數 × (1 + 權重 × log10(1 + 值))），可以多次
  --             之後都當查詢

查詢語法：
  a b            每個詞都要有（找不到時放寬成任一個）
  a OR b         有一個就好
  +a -b          一定要有 / 有就不要
  "a b"          片語（-"a b" 不要這個片語）
  title:a        詞在標題      tag:a     有這個標籤      site:a.org   網址主機
  stars:>=100    meta 數字比較（> >= < <= =）
  lean:4  license:apache*   meta 字串（不分大小寫，可用 * ?）"#;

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
            "--boost" => a.boost.extend(rusearch::parse_boost(&val("--boost")?)?),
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
            files,
            out,
            add,
            delete_file,
            body,
            grams,
            heap_mb,
            filter,
        } => cmd_index(IndexArgs {
            files: &files,
            out: &out,
            add,
            delete_file: delete_file.as_deref(),
            body: body.as_deref().map(BodyMode::parse).transpose()?,
            grams: grams.as_deref().map(parse_grams).transpose()?,
            heap: heap_mb << 20,
            filter: filter.as_deref().map(load_filter).transpose()?,
        }),
        Cmd::Delete { index, ids, file } => cmd_delete(&index, ids, file.as_deref()),
        Cmd::Compact { index } => cmd_compact(&index),
        Cmd::Refresh {
            files,
            out,
            deleted,
            concurrency,
            delay_ms,
            timeout,
            user_agent,
            ignore_robots,
            quiet,
        } => {
            let opts = rusearch::refresh::RefreshOptions {
                fetch: fetch::FetchOptions {
                    user_agent: format!(
                        "{user_agent}/{} (+https://github.com/ccc-claude-opus/rusearch)",
                        rusearch::VERSION
                    ),
                    timeout: std::time::Duration::from_secs(timeout),
                    ..Default::default()
                },
                agent: user_agent,
                respect_robots: !ignore_robots,
                delay: std::time::Duration::from_millis(delay_ms),
                concurrency,
            };
            cmd_refresh(&files, &out, deleted.as_deref(), &opts, quiet)
        }
        Cmd::Filter {
            config,
            files,
            out,
            verbose,
        } => cmd_filter(&load_filter(&config)?, &files, &out, verbose),
        Cmd::Stats { index, json } => cmd_stats(&index, json),
        Cmd::Get { index, id } => {
            let e = Engine::open(&index)?;
            match e.get(&id)? {
                Some(d) => println!("{}", d.to_json_line()),
                None => bail!("沒有 id 為 {id} 的文件"),
            }
            Ok(())
        }
        Cmd::Export {
            index,
            out,
            max,
            boost,
            query,
        } => {
            let e = Engine::open(&index)?;
            let mut b = Vec::new();
            for x in &boost {
                b.extend(rusearch::parse_boost(x)?);
            }
            let rows = e.export(&query.join(" "), max, &b)?;
            let mut text = String::new();
            for r in &rows {
                text.push_str(&serde_json::to_string(r)?);
                text.push('\n');
            }
            match out {
                Some(p) => {
                    std::fs::write(&p, text).with_context(|| format!("寫不了 {}", p.display()))?;
                    eprintln!("匯出 {} 筆 → {}", rows.len(), p.display());
                }
                None => print!("{text}"),
            }
            Ok(())
        }
        Cmd::Pack { index, out } => {
            let t0 = Instant::now();
            let b = rusearch::pack::pack_dir(&index)?;
            std::fs::write(&out, &b).with_context(|| format!("寫不了 {}", out.display()))?;
            eprintln!(
                "{}：{}，{:.2} 秒",
                out.display(),
                human_bytes(b.len() as u64),
                t0.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Cmd::Fetch {
            url,
            links,
            json,
            timeout,
        } => cmd_fetch(&url, links, json, timeout),
        Cmd::Crawl {
            config,
            out,
            state,
            max_pages,
            concurrency,
            quiet,
        } => cmd_crawl(
            &config,
            &out,
            state.as_deref(),
            max_pages,
            concurrency,
            quiet,
        ),
        Cmd::Github {
            config,
            out,
            state,
            max_repos,
            query,
            since,
            quiet,
        } => cmd_github(
            &config,
            &out,
            state.as_deref(),
            max_repos,
            query,
            since,
            quiet,
        ),
        Cmd::Extract {
            file,
            base,
            links,
            json,
        } => {
            let bytes =
                std::fs::read(&file).with_context(|| format!("讀不到 {}", file.display()))?;
            let base = base.unwrap_or_else(|| "file:///".into());
            let r = fetch::Response {
                url: base.clone(),
                final_url: base,
                status: 200,
                content_type: "text/html".into(),
                body: bytes,
                ..Default::default()
            };
            let p = fetch::response_to_page(&r).expect("html is supported");
            print_page(&p, links, json);
            Ok(())
        }
        Cmd::Bench {
            index,
            rounds,
            warmup,
            n,
            boost,
            json,
            queries,
        } => cmd_bench(&index, rounds, warmup, n, &boost, json, queries),
        Cmd::Tokenize { query, grams, text } => {
            let t = text.join(" ");
            let g = parse_grams(&grams)?;
            if query {
                println!("{}", Query::parse(&t, g).show());
            } else {
                println!("{}", tokenize(&t, g).join(" | "));
            }
            Ok(())
        }
    }
}

fn cmd_fetch(url: &str, links: bool, json: bool, timeout: u64) -> Result<()> {
    let u = rusearch::urlx::normalize(url).ok_or_else(|| anyhow::anyhow!("網址不合法：{url}"))?;
    let f = fetch::Fetcher::new(fetch::FetchOptions {
        timeout: std::time::Duration::from_secs(timeout),
        ..Default::default()
    })?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let r = rt.block_on(f.fetch(&u, &[]));
    if let Some(e) = &r.error {
        bail!("{e}");
    }
    eprintln!("HTTP {} {} {}", r.status, r.content_type, r.final_url);
    let Some(p) = fetch::response_to_page(&r) else {
        bail!("不支援的內容型別：{}", r.content_type);
    };
    print_page(&p, links, json);
    if !r.ok() {
        bail!("HTTP {}", r.status);
    }
    Ok(())
}

fn cmd_crawl(
    config: &Path,
    out: &Path,
    state: Option<&Path>,
    max_pages: Option<usize>,
    concurrency: Option<usize>,
    quiet: bool,
) -> Result<()> {
    use rusearch::crawl::{CrawlConfig, CrawlEnv, CrawlState, crawl};
    use std::io::Write;
    let text = std::fs::read_to_string(config)
        .with_context(|| format!("讀不到設定檔 {}", config.display()))?;
    let mut cfg = CrawlConfig::from_json(&text)
        .with_context(|| format!("設定檔 {} 有誤", config.display()))?;
    if let Some(n) = max_pages {
        cfg.max_pages = n;
    }
    if let Some(n) = concurrency {
        cfg.concurrency = n;
    }
    let flt = match &cfg.filter {
        Some(v) => DocFilter::from_value(v).context("設定檔的 filter 有誤")?,
        None => DocFilter::default(),
    };
    let mut st = CrawlState::init(&cfg);
    if let Some(sp) = state
        && sp.exists()
    {
        st = serde_json::from_str(&std::fs::read_to_string(sp)?)
            .with_context(|| format!("狀態檔 {} 有誤", sp.display()))?;
        eprintln!(
            "接續爬取：已抓 {} 頁，佇列還有 {} 個網址",
            st.fetched,
            st.queue.len()
        );
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out)
        .with_context(|| format!("寫不了 {}", out.display()))?;
    let mut w = std::io::BufWriter::new(f);
    let t0 = Instant::now();
    let mut emit = |d: &rusearch::doc::Doc| -> Result<()> {
        writeln!(w, "{}", d.to_json_line())?;
        w.flush()?;
        if !quiet {
            eprintln!("收錄：{}", d.url);
        }
        Ok(())
    };
    let accept = |d: &rusearch::doc::Doc| flt.check(d);
    let mut log = |m: &str| {
        if !quiet {
            eprintln!("{m}");
        }
    };
    let mut checkpoint = |s: &CrawlState| -> Result<()> {
        if let Some(sp) = state {
            let tmp = sp.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_string(s)? + "\n")?;
            std::fs::rename(&tmp, sp)?;
        }
        Ok(())
    };
    let env = CrawlEnv {
        emit: &mut emit,
        accept: &accept,
        log: &mut log,
        checkpoint_every: 20,
        checkpoint: &mut checkpoint,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let st = rt.block_on(crawl(&cfg, env, st))?;
    eprintln!(
        "抓了 {} 頁，收錄 {} 份，佇列還有 {} 個，{:.1} 秒",
        st.fetched,
        st.emitted,
        st.queue.len(),
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_github(
    config: &Path,
    out: &Path,
    state: Option<&Path>,
    max_repos: Option<usize>,
    query: Option<String>,
    since: Option<String>,
    quiet: bool,
) -> Result<()> {
    use rusearch::github::{GhConfig, GhEnv, GhState, api_headers, run_github, since_query};
    use std::io::Write;
    let text = std::fs::read_to_string(config)
        .with_context(|| format!("讀不到設定檔 {}", config.display()))?;
    let mut cfg =
        GhConfig::from_json(&text).with_context(|| format!("設定檔 {} 有誤", config.display()))?;
    if let Some(n) = max_repos {
        cfg.max_repos = n;
    }
    if let Some(q) = query {
        cfg.query = q;
    }
    if let Some(d) = since {
        if rusearch::util::parse_date(&d).is_none() || d.len() != 10 {
            bail!("--since 要是日期（YYYY-MM-DD），收到 {d}");
        }
        cfg.query = since_query(&cfg.query, &d);
    }
    let flt = match &cfg.filter {
        Some(v) => DocFilter::from_value(v).context("設定檔的 filter 有誤")?,
        None => DocFilter::default(),
    };
    let (lo, hi) = cfg.range();
    let mut st = GhState::init(lo, hi);
    if let Some(sp) = state
        && sp.exists()
    {
        st = serde_json::from_str(&std::fs::read_to_string(sp)?)
            .with_context(|| format!("狀態檔 {} 有誤", sp.display()))?;
        eprintln!(
            "接續：已收 {} 個 repo，還有 {} 段日期範圍",
            st.emitted,
            st.ranges.len()
        );
    }
    let token = std::env::var(&cfg.token_env).ok();
    let (headers, has_token) = api_headers(token.as_deref());
    if !has_token {
        eprintln!(
            "沒有 {}：搜尋每分鐘只能 10 次，間隔改成 6.5 秒",
            cfg.token_env
        );
        cfg.search_delay_ms = cfg.search_delay_ms.max(6500);
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out)
        .with_context(|| format!("寫不了 {}", out.display()))?;
    let mut w = std::io::BufWriter::new(f);
    let t0 = Instant::now();
    let mut emit = |d: &Doc| -> Result<()> {
        writeln!(w, "{}", d.to_json_line())?;
        w.flush()?;
        if !quiet {
            eprintln!("收錄：{}", d.title);
        }
        Ok(())
    };
    let accept = |d: &Doc| flt.check(d);
    let mut log = |m: &str| {
        if !quiet {
            eprintln!("{m}");
        }
    };
    let mut checkpoint = |s: &GhState| -> Result<()> {
        if let Some(sp) = state {
            let tmp = sp.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_string(s)? + "\n")?;
            std::fs::rename(&tmp, sp)?;
        }
        Ok(())
    };
    let env = GhEnv {
        emit: &mut emit,
        accept: &accept,
        log: &mut log,
        checkpoint: &mut checkpoint,
        api_headers: headers,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let st = rt.block_on(run_github(&cfg, env, st))?;
    eprintln!(
        "搜尋 {} 次，收 {} 個 repo，略過 {} 個，{:.1} 秒{}",
        st.searches,
        st.emitted,
        st.skipped,
        t0.elapsed().as_secs_f64(),
        if st.done() {
            ""
        } else {
            "（還沒做完，用同一個 --state 接著）"
        }
    );
    Ok(())
}

fn print_page(p: &fetch::FetchedPage, links: bool, json: bool) {
    if json {
        println!("{}", p.doc.to_json_line());
    } else {
        println!("標題：{}", p.doc.title);
        println!("網址：{}", p.doc.url);
        if p.noindex {
            println!("標記：noindex");
        }
        if p.nofollow {
            println!("標記：nofollow");
        }
        println!("內文：{} 字", p.doc.body.chars().count());
        println!("連結：{} 個", p.links.len());
        println!("----");
        println!("{}", p.doc.body.chars().take(600).collect::<String>());
    }
    if links {
        for l in &p.links {
            let nf = if l.nofollow { " (nofollow)" } else { "" };
            println!("{}\t{}{nf}", l.url, l.text);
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
    let opts = SearchOptions {
        n: a.n,
        offset: a.offset,
        mode: a.mode,
        boost: a.boost,
        ..Default::default()
    };
    let (engine, query) = if let Some(dir) = &a.index {
        (Engine::open(dir)?, a.args.join(" "))
    } else {
        let Some((file, q)) = a.args.split_first() else {
            bail!("{SEARCH_HELP}")
        };
        (memory_engine(&read_jsonl(Path::new(file))?)?, q.join(" "))
    };
    if query.trim().is_empty() {
        bail!("沒有查詢");
    }
    let r = engine.search(&query, &opts)?;
    print_results(&r, a.json)
}

/// 直接搜 JSONL：在記憶體裡建索引。
fn memory_engine(docs: &[rusearch::doc::Doc]) -> Result<Engine> {
    let mut w = Writer::create(ram(), Grams::default(), BodyMode::Full, 64 << 20)?;
    for d in docs {
        w.add(d)?;
    }
    w.commit()?;
    Engine::from_index(w.finish()?)
}

fn parse_grams(s: &str) -> Result<Grams> {
    Grams::parse(s).ok_or_else(|| {
        anyhow::anyhow!("不認得的 n 字切法：{s}（可用 biend、unibi、uni、unibitri）")
    })
}

fn load_filter(p: &Path) -> Result<DocFilter> {
    let text =
        std::fs::read_to_string(p).with_context(|| format!("讀不到過濾條件 {}", p.display()))?;
    DocFilter::from_config_json(&text).with_context(|| format!("過濾條件 {} 有誤", p.display()))
}

/// 依序讀每個 JSONL 檔的文件（`-` 是標準輸入）。
fn each_doc(files: &[PathBuf], mut f: impl FnMut(Doc) -> Result<()>) -> Result<()> {
    for file in files {
        if file.as_os_str() == "-" {
            for d in read_jsonl(file)? {
                f(d)?;
            }
        } else {
            for_each_doc(file, &mut f)?;
        }
    }
    Ok(())
}

fn cmd_filter(flt: &DocFilter, files: &[PathBuf], out: &Path, verbose: bool) -> Result<()> {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(
        std::fs::File::create(out).with_context(|| format!("寫不了 {}", out.display()))?,
    );
    let (mut kept, mut dropped) = (0usize, 0usize);
    let mut reasons: std::collections::HashMap<String, usize> = Default::default();
    each_doc(files, |d| {
        match flt.check(&d) {
            None => {
                writeln!(w, "{}", d.to_json_line())?;
                kept += 1;
            }
            Some(why) => {
                if verbose {
                    eprintln!("不收 {}：{why}", d.id);
                }
                let key = why.split('（').next().unwrap_or(&why).to_string();
                *reasons.entry(key).or_default() += 1;
                dropped += 1;
            }
        }
        Ok(())
    })?;
    w.flush()?;
    println!("收 {kept} 份，不收 {dropped} 份");
    let mut rs: Vec<_> = reasons.into_iter().collect();
    rs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (k, n) in rs {
        println!("  {k}：{n}");
    }
    Ok(())
}

struct IndexArgs<'a> {
    files: &'a [PathBuf],
    out: &'a Path,
    add: bool,
    delete_file: Option<&'a Path>,
    body: Option<BodyMode>,
    grams: Option<Grams>,
    heap: usize,
    filter: Option<DocFilter>,
}

/// 讀 id 清單：一行一個，空行和 `#` 開頭的略過。
fn read_ids(path: &Path) -> Result<Vec<String>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("讀不到 {}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

fn is_index_dir(p: &Path) -> bool {
    p.join("meta.json").exists()
}

/// 開已有的索引來寫。
fn open_writer(index: &Path, heap: usize) -> Result<Writer> {
    if !is_index_dir(index) {
        bail!("{} 不是索引目錄", index.display());
    }
    let idx = rusearch::tantivy::Index::open(tantivy_dir::mmap(index)?)?;
    Writer::open_index(idx, heap)
}

fn cmd_index(a: IndexArgs) -> Result<()> {
    let out = a.out;
    if a.files.is_empty() && a.delete_file.is_none() {
        bail!("要給文件 JSONL（或 --add --delete-file）");
    }
    if a.delete_file.is_some() && !a.add {
        bail!("--delete-file 要配 --add（不加 --add 會整個重建）");
    }
    let adding = a.add && is_index_dir(out);
    if !adding && out.exists() {
        let empty = std::fs::read_dir(out)?.next().is_none();
        if !is_index_dir(out) && !empty {
            bail!(
                "{} 已經存在，而且不是索引目錄；為了安全不覆蓋",
                out.display()
            );
        }
        if is_index_dir(out) {
            std::fs::remove_dir_all(out)?;
        }
    }
    let t0 = Instant::now();
    let before = if adding {
        Engine::open(out)?.num_docs()
    } else {
        0
    };
    let mut w = if adding {
        let w = open_writer(out, a.heap)?;
        if let Some(b) = a.body
            && b != w.info.body
        {
            eprintln!(
                "注意：索引的內文存法是 {}，--body 不改它",
                w.info.body.name()
            );
        }
        if let Some(g) = a.grams
            && g != w.info.grams
        {
            eprintln!("注意：索引的 n 字切法是 {:?}，--grams 不改它", w.info.grams);
        }
        w
    } else {
        std::fs::create_dir_all(out)?;
        Writer::create(
            tantivy_dir::mmap(out)?,
            a.grams.unwrap_or_default(),
            a.body.unwrap_or_default(),
            a.heap,
        )?
    };
    if let Some(p) = a.delete_file {
        for id in read_ids(p)? {
            w.delete(&id);
        }
    }
    let mut skipped = 0usize;
    each_doc(a.files, |d| {
        if a.filter.as_ref().is_some_and(|f| !f.accepts(&d)) {
            skipped += 1;
            return Ok(());
        }
        w.add(&d)
    })?;
    if a.filter.is_some() {
        eprintln!("過濾掉 {skipped} 份");
    }
    w.commit()?;
    if !adding {
        w.merge_all()?;
    }
    let (added, deleted) = (w.added, w.deleted);
    w.finish()?;
    let e = Engine::open(out)?;
    if adding {
        let s = e.stats()?;
        eprintln!(
            "加 {added} 份、要刪 {deleted} 個 id，文件 {before} → {}，{} 個分段，{:.2} 秒，索引 {}",
            s.docs,
            s.segments,
            t0.elapsed().as_secs_f64(),
            human_bytes(dir_bytes(out))
        );
    } else {
        eprintln!(
            "{} 份文件，{:.2} 秒，索引 {}",
            e.num_docs(),
            t0.elapsed().as_secs_f64(),
            human_bytes(dir_bytes(out))
        );
    }
    Ok(())
}

fn cmd_delete(index: &Path, mut ids: Vec<String>, file: Option<&Path>) -> Result<()> {
    if let Some(f) = file {
        ids.extend(read_ids(f)?);
    }
    if ids.is_empty() {
        bail!("要給 id 或 --file");
    }
    let before = Engine::open(index)?.num_docs();
    let mut w = open_writer(index, 64 << 20)?;
    for id in &ids {
        w.delete(id);
    }
    w.commit()?;
    w.finish()?;
    let after = Engine::open(index)?.num_docs();
    eprintln!(
        "刪了 {} 份（給了 {} 個 id），剩 {after} 份",
        before - after,
        ids.len()
    );
    Ok(())
}

fn cmd_compact(index: &Path) -> Result<()> {
    let t0 = Instant::now();
    let seg0 = Engine::open(index)?.stats()?.segments;
    let size0 = dir_bytes(index);
    let mut w = open_writer(index, 64 << 20)?;
    w.merge_all()?;
    w.finish()?;
    // 合併後舊分段的檔案由 Tantivy 清掉
    let idx = rusearch::tantivy::Index::open(tantivy_dir::mmap(index)?)?;
    let gc: rusearch::tantivy::IndexWriter = idx.writer_with_num_threads(1, 20 << 20)?;
    gc.garbage_collect_files().wait()?;
    drop(gc);
    let s = Engine::open(index)?.stats()?;
    eprintln!(
        "分段 {seg0} → {}，{} → {}，{:.2} 秒",
        s.segments,
        human_bytes(size0),
        human_bytes(dir_bytes(index)),
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

fn cmd_refresh(
    files: &[PathBuf],
    out: &Path,
    deleted: Option<&Path>,
    opts: &rusearch::refresh::RefreshOptions,
    quiet: bool,
) -> Result<()> {
    use rusearch::refresh::{Outcome, refresh};
    use std::io::Write;
    let mut docs = Vec::new();
    each_doc(files, |d| {
        docs.push(d);
        Ok(())
    })?;
    let docs = rusearch::doc::dedup_last(docs);
    let total = docs.len();
    let mut w = std::io::BufWriter::new(
        std::fs::File::create(out).with_context(|| format!("寫不了 {}", out.display()))?,
    );
    let mut gone: Vec<String> = Vec::new();
    let t0 = Instant::now();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let counts = rt.block_on(refresh(docs, opts, &mut |d, o| {
        match o {
            Outcome::Changed(n) => writeln!(w, "{}", n.to_json_line())?,
            Outcome::Moved(n) => {
                writeln!(w, "{}", n.to_json_line())?;
                gone.push(d.id.clone());
            }
            Outcome::Gone(_) => gone.push(d.id.clone()),
            _ => {}
        }
        if !quiet && *o != Outcome::Skipped {
            let why = match o {
                Outcome::Gone(r) | Outcome::Error(r) => format!("（{r}）"),
                Outcome::Moved(n) => format!(" → {}", n.id),
                _ => String::new(),
            };
            eprintln!("{}{why}：{}", o.label(), d.id);
        }
        Ok(())
    }))?;
    w.flush()?;
    gone.sort();
    if let Some(p) = deleted {
        let mut text = gone.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        std::fs::write(p, text).with_context(|| format!("寫不了 {}", p.display()))?;
    } else if !gone.is_empty() {
        eprintln!(
            "有 {} 頁不見了，用 --deleted 檔案 存下來給 index --delete-file",
            gone.len()
        );
    }
    let parts: Vec<String> = counts.0.iter().map(|(k, v)| format!("{k} {v}")).collect();
    eprintln!(
        "{total} 頁：{}，{:.1} 秒",
        parts.join("、"),
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

/// 沒給查詢時的內建組：英文、中文、片語、欄位、meta 各一種。
const BENCH_QUERIES: &[&str] = &[
    "lean",
    "搜尋引擎",
    "\"proof search\"",
    "tag:lean4",
    "stars:>=100",
    "數",
];

fn cmd_bench(
    index: &Path,
    rounds: usize,
    warmup: usize,
    n: usize,
    boost: &[String],
    json: bool,
    queries: Vec<String>,
) -> Result<()> {
    if rounds == 0 {
        bail!("--rounds 至少 1");
    }
    if n == 0 {
        bail!("-n 至少 1");
    }
    let queries: Vec<String> = if queries.is_empty() {
        BENCH_QUERIES.iter().map(|s| s.to_string()).collect()
    } else {
        queries
    };
    let mut b = Vec::new();
    for x in boost {
        b.extend(rusearch::parse_boost(x)?);
    }
    let t0 = Instant::now();
    let e = Engine::open(index)?;
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let stats = e.stats()?;
    let opts = SearchOptions {
        n,
        boost: b,
        ..Default::default()
    };
    let pct = |sorted: &[f64], p: f64| -> f64 {
        let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
        sorted[i]
    };
    let mut rows = Vec::new();
    for q in &queries {
        let mut total = 0;
        for _ in 0..warmup {
            total = e.search(q, &opts)?.total;
        }
        let mut ms = Vec::with_capacity(rounds);
        for _ in 0..rounds {
            let t = Instant::now();
            let r = e.search(q, &opts)?;
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
            total = r.total;
            std::hint::black_box(r.count);
        }
        ms.sort_by(|a, b| a.total_cmp(b));
        rows.push(serde_json::json!({
            "query": q,
            "total": total,
            "rounds": rounds,
            "avgMs": round3(ms.iter().sum::<f64>() / ms.len() as f64),
            "p50Ms": round3(pct(&ms, 0.50)),
            "p95Ms": round3(pct(&ms, 0.95)),
            "maxMs": round3(*ms.last().unwrap()),
        }));
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "index": index.display().to_string(),
                "docs": stats.docs,
                "segments": stats.segments,
                "openMs": round3(open_ms),
                "n": n,
                "warmup": warmup,
                "queries": rows,
            }))?
        );
        return Ok(());
    }
    println!(
        "索引 {}：{} 份文件、{} 個分段，開啟 {:.2} ms；每查詢暖身 {warmup} 輪、計時 {rounds} 輪、回 {n} 筆",
        index.display(),
        stats.docs,
        stats.segments,
        open_ms
    );
    println!(
        "{:<24} {:>8} {:>9} {:>9} {:>9} {:>9}",
        "查詢", "筆數", "平均", "p50", "p95", "最慢"
    );
    for r in &rows {
        println!(
            "{:<24} {:>8} {:>8.3} {:>8.3} {:>8.3} {:>8.3}",
            r["query"].as_str().unwrap(),
            r["total"],
            r["avgMs"].as_f64().unwrap(),
            r["p50Ms"].as_f64().unwrap(),
            r["p95Ms"].as_f64().unwrap(),
            r["maxMs"].as_f64().unwrap(),
        );
    }
    println!("（單位：毫秒；含摘要產生，不含開索引）");
    Ok(())
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn cmd_stats(index: &Path, json: bool) -> Result<()> {
    let e = Engine::open(index)?;
    let s = e.stats()?;
    if json {
        println!("{}", serde_json::to_string(&s)?);
        return Ok(());
    }
    println!("文件數：{}", s.docs);
    println!("分段數：{}", s.segments);
    println!("詞數：{}", s.terms);
    println!("內文存法：{}", s.body);
    println!("n 字切法：{}", s.grams);
    println!("索引大小：{}", human_bytes(dir_bytes(index)));
    Ok(())
}

/// 用到的 Tantivy 目錄。
mod tantivy_dir {
    pub fn ram() -> rusearch::tantivy::directory::RamDirectory {
        rusearch::tantivy::directory::RamDirectory::create()
    }
    pub fn mmap(
        p: &std::path::Path,
    ) -> anyhow::Result<rusearch::tantivy::directory::MmapDirectory> {
        Ok(rusearch::tantivy::directory::MmapDirectory::open(p)?)
    }
}
