//! `kindcord`: launch Discord (Phoenix or Electron) with KindCord plugins.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use kindcord_core::{paths, PluginManager, Settings};
use kindcord_plugins::{builtin_plugin_names, builtin_plugins};
use kindcord_proxy::web::{start_web_ui, RunningWebUi, WebUiConfig};
use kindcord_proxy::{start_proxy, CaMaterial, ProxyConfig};

#[derive(Parser, Debug)]
#[command(
    name = "kindcord",
    version,
    about = "KindCord : Vencord réécrit en Rust, compatible avec Discord Phoenix et Discord Electron",
    long_about = "KindCord est une version modifiée de Vencord, réécrite en Rust.\n\
                  KindCord lance Discord (Phoenix ou Electron) derrière un proxy local.\n\
                  Les plugins Rust voient les requêtes REST et les événements du Gateway Discord,\n\
                  ce qui fonctionne aussi sur le client Phoenix qui n'a pas de JavaScript."
)]
struct Cli {
    /// Fichier settings.json (par défaut : dossier de config de l'utilisateur)
    #[arg(long, global = true, value_name = "FICHIER")]
    settings: Option<PathBuf>,

    /// Dossier des données des plugins (par défaut : dossier de données de l'utilisateur)
    #[arg(long, global = true, value_name = "DOSSIER")]
    data_dir: Option<PathBuf>,

    /// Dossier de l'autorité de certification locale
    #[arg(long, global = true, value_name = "DOSSIER")]
    ca_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commande,
}

#[derive(Subcommand, Debug)]
enum Commande {
    /// Démarrer le proxy et lancer Discord avec les plugins actifs
    Run(RunArgs),
    /// Lister les plugins intégrés et leur état
    Plugins,
    /// Activer un plugin dans settings.json
    Enable {
        /// Nom du plugin (nom Vencord)
        name: String,
    },
    /// Désactiver un plugin dans settings.json
    Disable {
        /// Nom du plugin (nom Vencord)
        name: String,
    },
    /// Afficher les réglages ou importer un settings.json de Vencord
    Settings {
        #[command(subcommand)]
        action: SettingsAction,
    },
    /// Afficher l'autorité de certification locale (la créer si besoin)
    Ca,
    /// Ouvrir l'interface web locale (plugins et historique) sans lancer Discord
    Web(WebArgs),
    /// Mettre à jour KindCord en relançant le script d'installation
    Update(UpdateArgs),
}

#[derive(clap::Args, Debug)]
struct UpdateArgs {
    /// Forcer la compilation depuis les sources (transmis à install.sh)
    #[arg(long)]
    from_source: bool,

    /// Ne pas créer les lanceurs du menu d'applications (transmis à install.sh)
    #[arg(long)]
    no_desktop: bool,
}

#[derive(clap::Args, Debug)]
struct WebArgs {
    /// Adresse d'écoute de l'interface web (port 0 = port libre choisi par le système)
    #[arg(long, default_value = "127.0.0.1:0")]
    listen: SocketAddr,
}

#[derive(clap::Args, Debug)]
struct RunArgs {
    /// Exécutable de Discord ou Discord Phoenix (détecté automatiquement si absent)
    #[arg(long, value_name = "EXE")]
    target: Option<PathBuf>,

    /// Type de client
    #[arg(long, value_enum, default_value_t = ClientKindArg::Auto)]
    kind: ClientKindArg,

    /// Adresse d'écoute du proxy (port 0 = port libre choisi par le système)
    #[arg(long, default_value = "127.0.0.1:0")]
    listen: SocketAddr,

    /// Adresse de l'interface web locale (port 0 = port libre choisi par le système)
    #[arg(long, default_value = "127.0.0.1:0")]
    web_listen: SocketAddr,

    /// Ne pas démarrer l'interface web locale
    #[arg(long)]
    no_web: bool,

    /// Ne pas charger le pont clavier natif (LD_PRELOAD, Linux)
    #[arg(long)]
    no_inject: bool,

    /// Afficher la commande et les variables d'environnement sans lancer Discord
    #[arg(long)]
    dry_run: bool,

    /// Arguments transmis à Discord (après --)
    #[arg(last = true)]
    args: Vec<String>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum ClientKindArg {
    Auto,
    Phoenix,
    Electron,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientKind {
    Phoenix,
    Electron,
}

impl ClientKind {
    fn label(self) -> &'static str {
        match self {
            ClientKind::Phoenix => "Discord Phoenix",
            ClientKind::Electron => "Discord Electron",
        }
    }
}

#[derive(Subcommand, Debug)]
enum SettingsAction {
    /// Afficher le chemin et le contenu de settings.json
    Show,
    /// Importer les réglages des plugins portés depuis un settings.json de Vencord
    Import {
        /// Fichier settings.json de Vencord
        path: PathBuf,
    },
}

fn settings_path(cli: &Cli) -> PathBuf {
    cli.settings.clone().unwrap_or_else(paths::settings_path)
}

fn data_dir(cli: &Cli) -> PathBuf {
    cli.data_dir.clone().unwrap_or_else(paths::data_dir)
}

fn ca_dir(cli: &Cli) -> PathBuf {
    cli.ca_dir.clone().unwrap_or_else(paths::ca_dir)
}

fn build_manager(settings: Settings, data_dir: PathBuf) -> PluginManager {
    PluginManager::new(settings, data_dir, builtin_plugins())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("hudsucker=warn")),
        )
        .with_writer(std::io::stderr)
        .without_time()
        .try_init();

    match &cli.command {
        Commande::Run(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("impossible de démarrer le runtime Tokio")?;
            runtime.block_on(run(cli.settings.clone(), cli.data_dir.clone(), cli.ca_dir.clone(), args))
        }
        Commande::Plugins => list_plugins(&cli),
        Commande::Enable { name } => set_plugin_enabled(&cli, name, true),
        Commande::Disable { name } => set_plugin_enabled(&cli, name, false),
        Commande::Settings { action } => match action {
            SettingsAction::Show => show_settings(&cli),
            SettingsAction::Import { path } => import_settings(&cli, path),
        },
        Commande::Ca => show_ca(&cli),
        Commande::Web(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("impossible de démarrer le runtime Tokio")?;
            runtime.block_on(web(cli.settings.clone(), cli.data_dir.clone(), args))
        }
        Commande::Update(args) => update(args),
    }
}

fn list_plugins(cli: &Cli) -> Result<()> {
    let path = settings_path(cli);
    let settings = Settings::load(&path).with_context(|| format!("lecture de {}", path.display()))?;
    let manager = build_manager(settings, data_dir(cli));
    println!("{:<22} {:<8} DESCRIPTION", "PLUGIN", "ACTIF");
    for name in manager.plugin_names() {
        let meta = manager.meta(name).expect("registered plugin has metadata");
        let active = if manager.is_enabled(name) { "oui" } else { "non" };
        println!("{:<22} {:<8} {}", meta.name, active, meta.description);
    }
    println!();
    println!("Réglages : {}", path.display());
    Ok(())
}

fn set_plugin_enabled(cli: &Cli, name: &str, enabled: bool) -> Result<()> {
    if !builtin_plugin_names().contains(&name) {
        bail!(
            "plugin inconnu : {name}. Plugins disponibles : {}",
            builtin_plugin_names().join(", ")
        );
    }
    let path = settings_path(cli);
    let mut settings =
        Settings::load(&path).with_context(|| format!("lecture de {}", path.display()))?;
    settings.set_enabled(name, enabled);
    settings
        .save(&path)
        .with_context(|| format!("écriture de {}", path.display()))?;
    println!(
        "{} {} dans {}",
        if enabled { "Activé :" } else { "Désactivé :" },
        name,
        path.display()
    );
    Ok(())
}

fn show_settings(cli: &Cli) -> Result<()> {
    let path = settings_path(cli);
    let settings =
        Settings::load(&path).with_context(|| format!("lecture de {}", path.display()))?;
    println!("# {}", path.display());
    println!("{}", serde_json::to_string_pretty(&settings)?);
    Ok(())
}

fn import_settings(cli: &Cli, source: &Path) -> Result<()> {
    let vencord = Settings::load(source)
        .with_context(|| format!("lecture du fichier Vencord {}", source.display()))?;
    let path = settings_path(cli);
    let mut ours = Settings::load(&path).with_context(|| format!("lecture de {}", path.display()))?;
    let known = builtin_plugin_names();
    let report = ours.import_vencord(&vencord, &known);
    ours.save(&path)
        .with_context(|| format!("écriture de {}", path.display()))?;
    println!("Import terminé dans {}", path.display());
    if report.imported.is_empty() {
        println!("Aucun plugin porté trouvé dans {}.", source.display());
    } else {
        println!("Plugins importés : {}", report.imported.join(", "));
    }
    if !report.skipped.is_empty() {
        println!(
            "{} plugin(s) Vencord ignoré(s) (non portés ou sans équivalent réseau) : {}",
            report.skipped.len(),
            report.skipped.join(", ")
        );
    }
    Ok(())
}

fn show_ca(cli: &Cli) -> Result<()> {
    let dir = ca_dir(cli);
    let ca = CaMaterial::load_or_create(&dir, true)
        .with_context(|| format!("chargement de l'autorité locale dans {}", dir.display()))?;
    println!("Certificat : {}", CaMaterial::cert_path(&dir).display());
    println!("Clé privée : {}", dir.join(kindcord_proxy::CA_KEY_FILE).display());
    println!("SPKI SHA-256 (base64) : {}", ca.spki_sha256_base64);
    println!("Domaines autorisés : {}", kindcord_proxy::CONSTRAINED_TO.join(", "));
    Ok(())
}

async fn run(
    settings_file: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
    ca_dir_override: Option<PathBuf>,
    args: &RunArgs,
) -> Result<()> {
    let settings_path = settings_file.unwrap_or_else(paths::settings_path);
    let data_dir = data_dir_override.unwrap_or_else(paths::data_dir);
    let ca_dir = ca_dir_override.unwrap_or_else(paths::ca_dir);

    let settings = Settings::load(&settings_path)
        .with_context(|| format!("lecture de {}", settings_path.display()))?;
    let messages_log = kindcord_plugins::message_log_path(&data_dir);
    let manager = Arc::new(PluginManager::new(settings, data_dir, builtin_plugins()));

    let ca = CaMaterial::load_or_create(&ca_dir, true)
        .with_context(|| format!("chargement de l'autorité locale dans {}", ca_dir.display()))?;
    let ca_cert_path = CaMaterial::cert_path(&ca_dir);

    let proxy = start_proxy(ProxyConfig::new(manager.clone(), ca.clone(), args.listen))
        .await
        .context("démarrage du proxy KindCord")?;
    let proxy_url = proxy.url();

    // Local web interface: plugin toggles and MessageLogger history.
    let web_ui: Option<RunningWebUi> = if args.no_web {
        None
    } else {
        let config = WebUiConfig {
            listen: args.web_listen,
            manager: Arc::clone(&manager),
            settings_path: Some(settings_path.clone()),
            messages_log,
        };
        match start_web_ui(config).await {
            Ok(ui) => Some(ui),
            Err(err) => {
                eprintln!("[kindcord] interface web indisponible : {err}");
                None
            }
        }
    };

    let (target, kind) = resolve_target(args)?;
    let mut command_args: Vec<String> = vec![format!("--proxy-server={proxy_url}")];
    if kind == ClientKind::Electron {
        command_args.push(format!(
            "--ignore-certificate-errors-spki-list={}",
            ca.spki_sha256_base64
        ));
    }
    command_args.extend(args.args.iter().cloned());

    let mut envs: Vec<(String, String)> = vec![
        ("SSL_CERT_FILE".into(), ca_cert_path.display().to_string()),
        ("HTTPS_PROXY".into(), proxy_url.clone()),
        ("https_proxy".into(), proxy_url.clone()),
        ("ALL_PROXY".into(), proxy_url.clone()),
        ("all_proxy".into(), proxy_url.clone()),
    ];

    // Optional native keyboard bridge (Linux): a Unix socket receives Shift
    // reports from libkindcord_inject.so, preloaded into Discord.
    #[cfg(target_os = "linux")]
    let input_bridge = if args.no_inject {
        None
    } else {
        let socket = paths::inject_socket_path();
        match kindcord_proxy::inject::start_input_bridge(&socket) {
            Ok(bridge) => Some(bridge),
            Err(err) => {
                eprintln!(
                    "[kindcord] pont clavier natif indisponible ({}): {err}",
                    socket.display()
                );
                None
            }
        }
    };
    #[cfg(target_os = "linux")]
    let mut native_lib: Option<PathBuf> = None;
    #[cfg(target_os = "linux")]
    if let Some(bridge) = &input_bridge {
        envs.push((
            "KINDCORD_INJECT_SOCKET".into(),
            bridge.path().display().to_string(),
        ));
        if let Some(lib) = find_inject_lib() {
            let preload = match std::env::var_os("LD_PRELOAD") {
                Some(existing) if !existing.is_empty() => {
                    format!("{}:{}", lib.display(), existing.to_string_lossy())
                }
                _ => lib.display().to_string(),
            };
            envs.push(("LD_PRELOAD".into(), preload));
            native_lib = Some(lib);
        }
    }

    println!("Proxy KindCord : {proxy_url}");
    println!("Autorité locale  : {}", ca_cert_path.display());
    match &web_ui {
        Some(ui) => println!("Interface web    : {}", ui.url()),
        None => println!("Interface web    : (désactivée)"),
    }
    #[cfg(target_os = "linux")]
    if input_bridge.is_some() {
        match &native_lib {
            Some(lib) => println!(
                "Pont clavier     : {} (socket {})",
                lib.display(),
                paths::inject_socket_path().display()
            ),
            None => println!(
                "Pont clavier     : inactif (libkindcord_inject.so introuvable, lancer `cargo build --release`)"
            ),
        }
    }
    println!(
        "Plugins actifs   : {}",
        if manager.active_plugin_names().is_empty() {
            "(aucun)".to_string()
        } else {
            manager.active_plugin_names().join(", ")
        }
    );
    println!("Client           : {} ({})", kind.label(), target.display());

    if args.dry_run {
        println!("Commande         : {}", target.display());
        for arg in &command_args {
            println!("  argument       : {arg}");
        }
        for (key, value) in &envs {
            println!("  {key}={value}");
        }
        proxy.shutdown().await;
        if let Some(ui) = web_ui {
            ui.shutdown().await;
        }
        #[cfg(target_os = "linux")]
        if let Some(bridge) = input_bridge {
            bridge.shutdown().await;
        }
        return Ok(());
    }

    let mut command = ProcessCommand::new(&target);
    command
        .args(&command_args)
        .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    let mut child = command
        .spawn()
        .with_context(|| format!("lancement de {}", target.display()))?;

    let status = tokio::select! {
        status = tokio::task::spawn_blocking(move || child.wait()) => {
            status.context("attente du processus Discord")??
        }
        _ = tokio::signal::ctrl_c() => {
            println!("\nArrêt demandé, fermeture du proxy.");
            proxy.shutdown().await;
            if let Some(ui) = web_ui {
                ui.shutdown().await;
            }
            #[cfg(target_os = "linux")]
            if let Some(bridge) = input_bridge {
                bridge.shutdown().await;
            }
            return Ok(());
        }
    };

    proxy.shutdown().await;
    if let Some(ui) = web_ui {
        ui.shutdown().await;
    }
    #[cfg(target_os = "linux")]
    if let Some(bridge) = input_bridge {
        bridge.shutdown().await;
    }
    match status.code() {
        Some(0) | None => Ok(()),
        Some(code) => {
            eprintln!("{} s'est terminé avec le code {code}", kind.label());
            std::process::exit(code);
        }
    }
}

async fn web(
    settings_file: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
    args: &WebArgs,
) -> Result<()> {
    let settings_path = settings_file.unwrap_or_else(paths::settings_path);
    let data_dir = data_dir_override.unwrap_or_else(paths::data_dir);
    let settings = Settings::load(&settings_path)
        .with_context(|| format!("lecture de {}", settings_path.display()))?;
    let messages_log = kindcord_plugins::message_log_path(&data_dir);
    let manager = Arc::new(PluginManager::new(settings, data_dir, builtin_plugins()));
    let ui = start_web_ui(WebUiConfig {
        listen: args.listen,
        manager,
        settings_path: Some(settings_path.clone()),
        messages_log: messages_log.clone(),
    })
    .await
    .context("démarrage de l'interface web")?;
    println!("Interface web : {}", ui.url());
    println!("Réglages      : {}", settings_path.display());
    println!("Historique    : {}", messages_log.display());
    println!("Appuyez sur Ctrl+C pour arrêter.");
    tokio::signal::ctrl_c()
        .await
        .context("attente de Ctrl+C")?;
    println!("\nArrêt de l'interface web.");
    ui.shutdown().await;
    Ok(())
}

fn install_script_url() -> String {
    let repo = std::env::var("KINDCORD_REPO")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "REFLEX60FPSMOBILE/KindCord".to_string());
    match std::env::var("KINDCORD_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
    {
        Some(version) => format!("https://github.com/{repo}/releases/download/{version}/install.sh"),
        None => format!("https://github.com/{repo}/releases/latest/download/install.sh"),
    }
}

/// Locate the installer script: `KINDCORD_INSTALL_SCRIPT`, the installed copy
/// `<prefix>/share/install.sh`, a copy next to the executable, or the
/// `install.sh` asset of the latest GitHub release (downloaded to a temp file).
/// Returns the path and whether the file is temporary.
fn find_install_script() -> Result<(PathBuf, bool)> {
    if let Some(path) = std::env::var_os("KINDCORD_INSTALL_SCRIPT") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok((path, false));
        }
        bail!(
            "KINDCORD_INSTALL_SCRIPT pointe vers un fichier introuvable : {}",
            path.display()
        );
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [dir.join("install.sh"), dir.join("../share/install.sh")] {
                if candidate.is_file() {
                    return Ok((std::fs::canonicalize(&candidate).unwrap_or(candidate), false));
                }
            }
        }
    }
    let url = install_script_url();
    let target = std::env::temp_dir().join(format!("kindcord-install-{}.sh", std::process::id()));
    let downloaded = ProcessCommand::new("curl")
        .args(["-fsSL", &url, "-o"])
        .arg(&target)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
        || ProcessCommand::new("wget")
            .args(["-qO"])
            .arg(&target)
            .arg(&url)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
    if !downloaded || !target.is_file() {
        let _ = std::fs::remove_file(&target);
        bail!(
            "script d'installation introuvable et téléchargement impossible ({url}).\n\
             Réinstallez avec : curl -fsSL https://raw.githubusercontent.com/REFLEX60FPSMOBILE/KindCord/main/install.sh | sh"
        );
    }
    Ok((target, true))
}

fn update(args: &UpdateArgs) -> Result<()> {
    let (script, temporary) = find_install_script()?;
    println!("Mise à jour de KindCord avec {}…", script.display());
    let mut command = ProcessCommand::new("sh");
    command.arg(&script);
    if args.from_source {
        command.arg("--from-source");
    }
    if args.no_desktop {
        command.arg("--no-desktop");
    }
    let status = command
        .status()
        .with_context(|| format!("exécution de {}", script.display()));
    if temporary {
        let _ = std::fs::remove_file(&script);
    }
    let status = status?;
    if !status.success() {
        bail!("l'installateur s'est terminé avec un échec ({status}).");
    }
    println!("Mise à jour terminée.");
    Ok(())
}

/// Locate `libkindcord_inject.so` (Linux). Checks `KINDCORD_INJECT_LIB`, then
/// the directory of the `kindcord` executable (where cargo puts cdylibs) and
/// the installed layout `<prefix>/bin/kindcord` + `<prefix>/lib/libkindcord_inject.so`.
#[cfg(target_os = "linux")]
fn find_inject_lib() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("KINDCORD_INJECT_LIB") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate in [
        dir.join("libkindcord_inject.so"),
        dir.join("../lib/libkindcord_inject.so"),
    ] {
        if candidate.is_file() {
            return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    None
}

fn resolve_target(args: &RunArgs) -> Result<(PathBuf, ClientKind)> {
    if let Some(target) = &args.target {
        if !target.is_file() {
            bail!("exécutable introuvable : {}", target.display());
        }
        let kind = match args.kind {
            ClientKindArg::Auto => infer_kind(target),
            ClientKindArg::Phoenix => ClientKind::Phoenix,
            ClientKindArg::Electron => ClientKind::Electron,
        };
        return Ok((target.clone(), kind));
    }

    let candidates = candidate_targets();
    let filtered: Vec<&(PathBuf, ClientKind)> = candidates
        .iter()
        .filter(|(_path, kind)| match args.kind {
            ClientKindArg::Auto => true,
            ClientKindArg::Phoenix => *kind == ClientKind::Phoenix,
            ClientKindArg::Electron => *kind == ClientKind::Electron,
        })
        .filter(|(path, _)| path.is_file())
        .collect();

    match filtered.first() {
        Some((path, kind)) => Ok((path.clone(), *kind)),
        None => bail!(
            "aucun Discord trouvé. Indiquez l'exécutable avec --target <chemin> \
             (par exemple ~/.local/opt/discord-phoenix/Discord pour Phoenix)."
        ),
    }
}

fn infer_kind(path: &Path) -> ClientKind {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("phoenix") {
        return ClientKind::Phoenix;
    }
    // The Linux Phoenix launcher is a small shell script named "Discord" that
    // execs bin/discord-phoenix.
    if let Ok(metadata) = std::fs::metadata(path) {
        if metadata.len() < 16 * 1024 {
            if let Ok(bytes) = std::fs::read(path) {
                let text = String::from_utf8_lossy(&bytes);
                if text.contains("discord-phoenix") {
                    return ClientKind::Phoenix;
                }
            }
        }
    }
    ClientKind::Electron
}

fn candidate_targets() -> Vec<(PathBuf, ClientKind)> {
    let mut list: Vec<(PathBuf, ClientKind)> = Vec::new();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    if cfg!(target_os = "windows") {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            list.push((
                local.join("Programs/Discord Phoenix/Discord.exe"),
                ClientKind::Phoenix,
            ));
            list.push((
                local.join("Programs/Discord Phoenix/discord-phoenix.exe"),
                ClientKind::Phoenix,
            ));
            // Classic Discord: newest app-* folder.
            if let Ok(entries) = std::fs::read_dir(local.join("Discord")) {
                let mut versions: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("app-"))
                    })
                    .collect();
                versions.sort();
                if let Some(newest) = versions.pop() {
                    list.push((newest.join("Discord.exe"), ClientKind::Electron));
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = &home {
            list.push((
                home.join("Applications/Discord Phoenix.app/Contents/MacOS/discord-phoenix"),
                ClientKind::Phoenix,
            ));
            list.push((
                home.join("Applications/Discord.app/Contents/MacOS/Discord"),
                ClientKind::Electron,
            ));
        }
        list.push((
            PathBuf::from("/Applications/Discord Phoenix.app/Contents/MacOS/discord-phoenix"),
            ClientKind::Phoenix,
        ));
        list.push((
            PathBuf::from("/Applications/Discord.app/Contents/MacOS/Discord"),
            ClientKind::Electron,
        ));
    } else {
        list.push((PathBuf::from("/usr/share/discord/Discord"), ClientKind::Electron));
        list.push((PathBuf::from("/opt/discord/Discord"), ClientKind::Electron));
        list.push((PathBuf::from("/usr/bin/discord"), ClientKind::Electron));
        list.push((PathBuf::from("/opt/discord-phoenix/Discord"), ClientKind::Phoenix));
        if let Some(home) = &home {
            list.push((
                home.join(".local/opt/discord-phoenix/Discord"),
                ClientKind::Phoenix,
            ));
            list.push((
                home.join(".local/opt/discord-phoenix/bin/discord-phoenix"),
                ClientKind::Phoenix,
            ));
        }
    }
    list
}
