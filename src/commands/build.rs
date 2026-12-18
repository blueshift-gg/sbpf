use {
    super::common::{create_keypair, deploy_dir, keypair_file, program_names},
    anyhow::{Context, Error, Result, bail},
    clap::{Args, ValueEnum},
    codespan_reporting::{
        diagnostic::{Diagnostic, Label},
        files::SimpleFiles,
        term,
    },
    sbpf_assembler::{
        AssembleErrors, Assembler, AssemblerOption, DebugMode, FileRegistry, FsFileResolver,
        SbpfArch, SourceOrigin, errors::CompileError,
    },
    std::{
        collections::HashMap,
        fs::create_dir_all,
        io,
        path::{Path, PathBuf},
        time::Instant,
    },
    termcolor::{ColorChoice, StandardStream},
};

#[derive(Args, Default)]
pub struct BuildArgs {
    #[arg(short = 'g', long, help = "Include debug information")]
    pub debug: bool,
    #[arg(
        short = 'a',
        long,
        default_value = "v3",
        help = "Target architecture (v0 or v3)"
    )]
    arch: ArchArg,
    #[arg(short = 'd', long, help = "Output deploy directory")]
    pub deploy_dir: Option<String>,
    #[arg(short = 'i', long, help = "Path to the input assembly file")]
    pub input: Option<String>,
}

#[derive(Clone, Copy, ValueEnum, Default)]
pub enum ArchArg {
    V0,
    #[default]
    V3,
}

impl From<ArchArg> for SbpfArch {
    fn from(arg: ArchArg) -> Self {
        match arg {
            ArchArg::V0 => SbpfArch::V0,
            ArchArg::V3 => SbpfArch::V3,
        }
    }
}

pub trait AsDiagnostic<FileId> {
    fn to_diagnostic(&self) -> Diagnostic<FileId>;
}

impl AsDiagnostic<()> for CompileError {
    fn to_diagnostic(&self) -> Diagnostic<()> {
        match self {
            CompileError::DuplicateLabel {
                span,
                original_span,
                ..
            } => Diagnostic::error()
                .with_message(self.to_string())
                .with_labels(vec![
                    Label::primary((), span.start..span.end).with_message(self.label()),
                    Label::secondary((), original_span.start..original_span.end)
                        .with_message("previous definition is here"),
                ]),
            _ => Diagnostic::error()
                .with_message(self.to_string())
                .with_labels(vec![
                    Label::primary((), self.span().start..self.span().end)
                        .with_message(self.label()),
                ]),
        }
    }
}

/// Render assembly errors against original source files using the FileRegistry.
///
/// Each error's `SourceOrigin` tells us which original file and line the error
/// came from, even if it was in a macro expansion or an included file.
fn emit_assembler_errors(assemble_errors: &AssembleErrors) -> Result<()> {
    let registry = &assemble_errors.file_registry;

    // Build a codespan SimpleFiles from the FileRegistry
    let mut files = SimpleFiles::new();
    let mut file_id_map: HashMap<u32, usize> = HashMap::new();

    for file_id in registry.file_ids() {
        let cs_id = files.add(
            registry.path(file_id).to_string(),
            registry.content(file_id).to_string(),
        );
        file_id_map.insert(file_id.index(), cs_id);
    }

    let writer = StandardStream::stderr(ColorChoice::Auto);
    let config = term::Config::default();

    for assembler_error in &assemble_errors.errors {
        let error = &assembler_error.error;

        if let Some(ref origin) = assembler_error.origin {
            // We have a resolved source origin -- point into the original file
            if let Some(&cs_file_id) = file_id_map.get(&(origin.file_id.index())) {
                let line_start = registry.line_byte_offset(origin.file_id, origin.line);
                let line_len = registry.line_length(origin.file_id, origin.line);
                let line_end = line_start + line_len;

                // If we have column info, highlight from that column to end of line.
                // Otherwise highlight the whole line.
                let highlight_start = if let Some(col) = assembler_error.column {
                    (line_start + col).min(line_end)
                } else {
                    line_start
                };

                let mut diagnostic = Diagnostic::error()
                    .with_message(error.to_string())
                    .with_labels(vec![
                        Label::primary(cs_file_id, highlight_start..line_end)
                            .with_message(error.label()),
                    ]);

                // Add macro expansion chain as notes
                let mut notes = Vec::new();
                build_expansion_notes(origin, registry, &mut notes);
                if !notes.is_empty() {
                    diagnostic = diagnostic.with_notes(notes);
                }

                term::emit_to_write_style(&mut writer.lock(), &config, &files, &diagnostic)?;
            } else {
                // File not in registry (shouldn't happen), fall back to text-only
                eprintln!("error: {}", error);
            }
        } else {
            // No origin -- preprocessor error without file context, just print the message
            eprintln!("error: {}", error);
        }
    }

    Ok(())
}

/// Build notes describing the macro expansion chain for an error.
fn build_expansion_notes(origin: &SourceOrigin, registry: &FileRegistry, notes: &mut Vec<String>) {
    if let Some(ref expansion) = origin.macro_expansion {
        // Note about which macro this is in
        let invocation = &expansion.invocation_origin;
        let inv_file = registry.path(invocation.file_id);
        notes.push(format!(
            "in expansion of macro '{}', invoked at {}:{}",
            expansion.macro_name, inv_file, invocation.line
        ));

        // Recurse for nested expansions
        if invocation.macro_expansion.is_some() {
            build_expansion_notes(invocation, registry, notes);
        }
    }
}

// Function to compile assembly with preprocessing (includes + macros)
fn compile_assembly(src: &str, deploy: &Path, debug: bool, arch: SbpfArch) -> Result<()> {
    let source_code = std::fs::read_to_string(src)
        .map_err(|e| Error::msg(format!("Failed to read '{}': {}", src, e)))?;

    // Build assembler options
    let debug_mode = if debug {
        let filename = Path::new(src)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown.s");
        let directory = Path::new(src)
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| ".".to_string());
        Some(DebugMode {
            filename: filename.to_string(),
            directory,
        })
    } else {
        None
    };

    let options = AssemblerOption {
        arch,
        debug_mode,
        ..AssemblerOption::default()
    };
    let assembler = Assembler::new(options);
    let resolver = FsFileResolver::new();

    let result = assembler.assemble_with_preprocess(&source_code, src, Some(&resolver));

    let bytecode = match result {
        Ok(bytecode) => bytecode,
        Err(assemble_errors) => {
            emit_assembler_errors(&assemble_errors)?;
            return Err(Error::msg("Compilation failed"));
        }
    };

    let file_name = Path::new(src).file_name().unwrap();

    // write bytecode to <filename>.so or <deploypath>/<filename>.so
    let output_path = deploy.join(file_name).with_extension("so");

    std::fs::write(output_path, bytecode)?;
    Ok(())
}

fn compile_result(path: &str, deploy: &Path, debug: bool, arch: SbpfArch) -> Result<()> {
    println!(
        "⚡️ Building \"{}\"{}",
        path,
        if debug { " (debug)" } else { "" }
    );
    let start = Instant::now();
    compile_assembly(path, deploy, debug, arch)?;
    let duration = start.elapsed();
    println!(
        "✅ \"{}\" built successfully in {}ms!",
        path,
        duration.as_micros() as f64 / 1000.0
    );
    Ok(())
}

pub fn build(args: BuildArgs, legacy: bool) -> Result<()> {
    let project = Path::new(".");
    let is_local_build = args.input.is_some();
    let deploy = match &args.deploy_dir {
        Some(dir) => PathBuf::from(dir),
        None if is_local_build => project.to_path_buf(),
        None => deploy_dir(project, legacy)?,
    };

    if let Some(input) = args.input {
        create_dir_all(&deploy)?;
        return compile_result(&input, &deploy, args.debug, args.arch.into());
    }
    build_programs(&deploy, &program_names(project)?, &args)
}

pub(super) fn build_programs(deploy: &Path, names: &[String], args: &BuildArgs) -> Result<()> {
    if !Path::new("src").is_dir() {
        bail!(
            "Run this command from the root of an sbpf project containing 'src', or create one \
             with `sbpf init`."
        );
    }

    create_dir_all(deploy)?;
    for name in names {
        let keypair = keypair_file(deploy, name);
        if !keypair.is_file() {
            match create_keypair(&keypair) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && keypair.is_file() => {
                }
                result => {
                    result.with_context(|| format!("Failed to create {}", keypair.display()))?
                }
            }
        }
        compile_result(
            &format!("src/{name}/{name}.s"),
            deploy,
            args.debug,
            args.arch.into(),
        )?;
    }
    Ok(())
}
