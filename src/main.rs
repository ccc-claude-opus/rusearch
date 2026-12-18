use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use rusearch::doc::{for_each_doc, read_jsonl};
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
        /// 建索引的記憶體上限（MB）
        #[arg(long, default_value_t = DEFAULT_HEAP >> 20)]
        heap_mb: usize,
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
    /// 把索引打包成一個檔案（給 rucloud 網站）
    Pack {
        #[arg(short = 'i', long = "index")]
        index: PathBuf,
        #[arg(short = 'o', long = "out")]
        out: PathBuf,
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
            heap_mb,
        } => cmd_index(
            &file,
            &out,
            BodyMode::parse(&body)?,
            parse_grams(&grams)?,
            heap_mb << 20,
        ),
        Cmd::Stats { index, json } => cmd_stats(&index, json),
        Cmd::Get { index, id } => {
            let e = Engine::open(&index)?;
            match e.get(&id)? {
                Some(d) => println!("{}", d.to_json_line()),
                None => bail!("沒有 id 為 {id} 的文件"),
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
        Cmd::Tokenize { query, grams, text } => {
            let t = text.join(" ");
            let g = parse_grams(&grams)?;
            if query {
                let q = Query::parse(&t, g);
                let cl: Vec<String> = q.clauses.iter().map(|c| c.show()).collect();
                println!("{}", cl.join(" | "));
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
    let opts = SearchOptions {
        n: a.n,
        offset: a.offset,
        mode: a.mode,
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

fn cmd_index(file: &Path, out: &Path, body: BodyMode, grams: Grams, heap: usize) -> Result<()> {
    if out.exists() {
        let is_index = out.join("meta.json").exists();
        let empty = std::fs::read_dir(out)?.next().is_none();
        if !is_index && !empty {
            bail!(
                "{} 已經存在，而且不是索引目錄；為了安全不覆蓋",
                out.display()
            );
        }
        if is_index {
            std::fs::remove_dir_all(out)?;
        }
    }
    std::fs::create_dir_all(out)?;
    let t0 = Instant::now();
    let dir = tantivy_dir::mmap(out)?;
    let mut w = Writer::create(dir, grams, body, heap)?;
    if file.as_os_str() == "-" {
        for d in read_jsonl(file)? {
            w.add(&d)?;
        }
    } else {
        for_each_doc(file, |d| w.add(&d))?;
    }
    w.commit()?;
    w.merge_all()?;
    let added = w.added;
    w.finish()?;
    eprintln!(
        "{} 份文件，{:.2} 秒，索引 {}",
        added,
        t0.elapsed().as_secs_f64(),
        human_bytes(dir_bytes(out))
    );
    Ok(())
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
