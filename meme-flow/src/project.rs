//! project コマンド。

use std::path::Path;

use serde_json::{Value, json};

use crate::config::{self, Project};
use crate::error::Result;

fn as_json(name: &str, project: &Project) -> Value {
    let servers: Vec<_> = project.servers.keys().collect();
    json!({"name": name, "root": project.root, "gtd_project": project.gtd_project, "articles": project.articles, "run": project.run, "servers": servers})
}

pub fn add(dir: &Path, name: Option<String>, gtd_project: Option<u64>, json: bool) -> Result<()> {
    let (name, root) = config::add_project(dir, name, gtd_project)?;
    if json {
        println!("{}", json!({"name": name, "root": root, "gtd_project": gtd_project}));
    } else {
        println!("Added project {name}: {}", root.display());
        println!("Add commands for mflw run under [projects.{name}.run] in {}", config::path()?.display());
    }
    Ok(())
}

pub fn list(json: bool) -> Result<()> {
    let config = config::load()?;
    if json {
        println!("{}", Value::from_iter(config.projects.iter().map(|(name, project)| as_json(name, project))));
    } else if config.projects.is_empty() {
        println!("No projects. Add one: mflw project add PATH");
    }
    for (name, project) in config.projects.iter().filter(|_| !json) {
        println!("{name}  {}", project.root.display());
    }
    Ok(())
}

pub fn show(name: &str, json: bool) -> Result<()> {
    let config = config::load()?;
    let project = config.project(name)?;
    if json {
        println!("{}", as_json(name, project));
        return Ok(());
    }
    println!("{name}\nroot: {}", project.root.display());
    if let Some(id) = project.gtd_project {
        println!("gtd project: {id}");
    }
    if !project.articles.is_empty() {
        println!("articles: {}", project.articles.iter().map(u64::to_string).collect::<Vec<_>>().join(", "));
    }
    if project.run.is_empty() {
        println!("run: none. Add commands under [projects.{name}.run] in {}", config::path()?.display());
    } else {
        println!("run:");
    }
    for (name, command) in &project.run {
        println!("  {name}: {command}");
    }
    if !project.servers.is_empty() {
        println!("servers: {}", project.servers.keys().cloned().collect::<Vec<_>>().join(", "));
    }
    Ok(())
}
