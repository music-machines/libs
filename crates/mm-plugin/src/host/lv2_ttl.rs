//! Reading the Turtle files of an `.lv2` bundle: what plugins it holds and what
//! is said about each.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use oxrdf::{NamedOrBlankNode, Term};
use oxttl::TurtleParser;

use crate::types::PluginDescriptor;

pub(crate) const LV2: &str = "http://lv2plug.in/ns/lv2core#";
pub(crate) const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
pub(crate) const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const RDFS_SEE_ALSO: &str = "http://www.w3.org/2000/01/rdf-schema#seeAlso";
const RDFS_COMMENT: &str = "http://www.w3.org/2000/01/rdf-schema#comment";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const DOAP: &str = "http://usefulinc.com/ns/doap#";
const FOAF_NAME: &str = "http://xmlns.com/foaf/0.1/name";

/// Plugins in one bundle; LSP has a couple of hundred.
const MAX_PLUGINS: usize = 2000;
const MAX_FILE: u64 = 32 << 20;

/// The object of a statement.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    /// An IRI or the label of a blank node; both can be a subject.
    Node(String),
    Text(String),
}

impl Value {
    pub fn node(&self) -> Option<&str> {
        match self {
            Self::Node(n) => Some(n),
            Self::Text(_) => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(t) => Some(t),
            Self::Node(_) => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self.text()? {
            "true" => Some(1.0),
            "false" => Some(0.0),
            t => t.trim().parse().ok().filter(|n: &f64| n.is_finite()),
        }
    }
}

/// The statements read so far, by subject.
#[derive(Default)]
pub(crate) struct Graph {
    statements: HashMap<String, Vec<(String, Value)>>,
    read: HashSet<PathBuf>,
}

impl Graph {
    pub fn all<'a>(&'a self, s: &str, p: &'a str) -> impl Iterator<Item = &'a Value> {
        self.statements
            .get(s)
            .into_iter()
            .flatten()
            .filter(move |(q, _)| q == p)
            .map(|(_, v)| v)
    }

    pub fn one(&self, s: &str, p: &str) -> Option<&Value> {
        self.statements
            .get(s)?
            .iter()
            .find(|(q, _)| q == p)
            .map(|(_, v)| v)
    }

    pub fn text(&self, s: &str, p: &str) -> Option<&str> {
        self.one(s, p)?.text()
    }

    pub fn number(&self, s: &str, p: &str) -> Option<f64> {
        self.one(s, p)?.number()
    }

    /// Whether `s p o` has been said.
    pub fn has(&self, s: &str, p: &str, o: &str) -> bool {
        self.all(s, p).any(|v| v.node() == Some(o))
    }

    pub fn is_a(&self, s: &str, class: &str) -> bool {
        self.has(s, RDF_TYPE, class)
    }

    fn read(&mut self, path: &Path) -> Result<()> {
        if !self.read.insert(path.to_path_buf()) {
            return Ok(());
        }
        let size = std::fs::metadata(path)
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        if size > MAX_FILE {
            bail!("{} is too large", path.display());
        }
        let text = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        // Blank node labels are only unique within a file.
        let file = self.read.len();
        let blank = |id: &str| format!("_:{file}.{id}");
        // Lenient: published bundles have IRIs a strict parser refuses, such as
        // two `#` in a preset's name.
        let parser = TurtleParser::new()
            .lenient()
            .with_base_iri(file_iri(path))?;
        for triple in parser.for_slice(&text) {
            let triple = triple.with_context(|| format!("parsing {}", path.display()))?;
            let subject = match triple.subject {
                NamedOrBlankNode::NamedNode(n) => n.into_string(),
                NamedOrBlankNode::BlankNode(b) => blank(b.as_str()),
            };
            let object = match triple.object {
                Term::NamedNode(n) => Value::Node(n.into_string()),
                Term::BlankNode(b) => Value::Node(blank(b.as_str())),
                Term::Literal(l) => {
                    // Keep the English or untagged one of several languages.
                    if l.language().is_some_and(|l| !l.starts_with("en")) {
                        continue;
                    }
                    Value::Text(l.value().to_string())
                }
                #[allow(unreachable_patterns)]
                _ => continue,
            };
            self.statements
                .entry(subject)
                .or_default()
                .push((triple.predicate.into_string(), object));
        }
        Ok(())
    }
}

fn file_iri(path: &Path) -> String {
    let mut iri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            iri.push(b as char);
        } else {
            iri.push_str(&format!("%{b:02X}"));
        }
    }
    iri
}

/// The file a `file:` IRI names.
pub(crate) fn iri_path(iri: &str) -> Option<PathBuf> {
    let rest = iri.strip_prefix("file://")?.split('#').next()?.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    let mut i = 0;
    while i < rest.len() {
        let hex = (rest[i] == b'%')
            .then(|| rest.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(rest[i]);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(OsString::from_vec(out)))
}

/// An `.lv2` folder with its manifest read.
pub(crate) struct Bundle {
    pub dir: PathBuf,
    pub graph: Graph,
    /// The plugins the manifest declares, sorted.
    plugins: Vec<String>,
}

impl Bundle {
    pub fn open(dir: &Path) -> Result<Self> {
        let dir = std::path::absolute(dir)?;
        let mut graph = Graph::default();
        graph.read(&dir.join("manifest.ttl"))?;
        let class = format!("{LV2}Plugin");
        let mut plugins: Vec<String> = graph
            .statements
            .keys()
            .filter(|s| graph.is_a(s, &class))
            .cloned()
            .collect();
        plugins.sort();
        plugins.truncate(MAX_PLUGINS);
        Ok(Self {
            dir,
            graph,
            plugins,
        })
    }

    /// Read the files that describe `uri`.
    pub fn describe(&mut self, uri: &str) -> Result<()> {
        if !self.plugins.iter().any(|p| p == uri) {
            bail!("no plugin {uri} in {}", self.dir.display());
        }
        self.read_more(uri)
    }

    /// Read the files `node` points at, as [`Self::describe`] does a plugin's.
    pub fn read_more(&mut self, node: &str) -> Result<()> {
        let files: Vec<PathBuf> = self
            .graph
            .all(node, RDFS_SEE_ALSO)
            .filter_map(|v| iri_path(v.node()?))
            .collect();
        for file in files {
            self.graph.read(&file)?;
        }
        Ok(())
    }

    pub fn descriptor(&self, uri: &str) -> PluginDescriptor {
        let g = &self.graph;
        let mut features: Vec<String> = g
            .all(uri, RDF_TYPE)
            .filter_map(|v| v.node()?.strip_prefix(LV2))
            .filter(|c| *c != "Plugin")
            .map(|c| c.trim_end_matches("Plugin").to_ascii_lowercase())
            .collect();
        // CLAP's names, which `PluginDescriptor` asks after.
        if features.iter().any(|f| f == "midi") {
            features.push("note-effect".into());
        } else if !features.iter().any(|f| f == "instrument") {
            features.push("audio-effect".into());
        }
        let doap = |p: &str| format!("{DOAP}{p}");
        let maintainer = |subject: &str| {
            let who = g.one(subject, &doap("maintainer"))?.node()?;
            g.text(who, FOAF_NAME)
        };
        let project = g.one(uri, &format!("{LV2}project")).and_then(Value::node);
        let vendor = maintainer(uri).or_else(|| maintainer(project?));
        let version = match (
            g.number(uri, &format!("{LV2}minorVersion")),
            g.number(uri, &format!("{LV2}microVersion")),
        ) {
            (Some(minor), Some(micro)) => format!("{minor}.{micro}"),
            _ => String::new(),
        };
        PluginDescriptor {
            id: uri.to_string(),
            name: g
                .text(uri, &doap("name"))
                .map_or_else(|| uri.to_string(), str::to_string),
            vendor: vendor.unwrap_or_default().to_string(),
            version,
            description: g
                .text(uri, &doap("shortdesc"))
                .or_else(|| g.text(uri, RDFS_COMMENT))
                .unwrap_or_default()
                .to_string(),
            features,
        }
    }

    /// Every plugin of the bundle. One whose files cannot be read is left out,
    /// unless that leaves nothing.
    pub fn descriptors(mut self) -> Result<Vec<PluginDescriptor>> {
        let mut out = Vec::new();
        let mut failure = None;
        for uri in self.plugins.clone() {
            match self.describe(&uri) {
                Ok(()) => out.push(self.descriptor(&uri)),
                Err(e) => {
                    eprintln!("mm-plugin-host: {uri}: {e:#}");
                    failure = Some(e);
                }
            }
        }
        match failure {
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }
}
