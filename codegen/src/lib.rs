#![doc(html_root_url = "https://docs.rs/qapi-codegen/0.11.3")]

//! Generates Rust types for the [QAPI schema language](https://qemu-project.gitlab.io/qemu/devel/qapi-code-gen.html#the-qapi-schema-language)

use qapi_parser::{Parser, QemuFileRepo, QemuRepo, spec};
use qapi_parser::spec::Spec;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::fs::File;
use std::io::{self, Write};
use std::mem::replace;

// kebab-case to PascalCase?
fn type_identifier<S: AsRef<str>>(id: S) -> String {
    identifier(id)
}

// kebab-case to snake_case
fn identifier<S: AsRef<str>>(id: S) -> String {
    let id = id.as_ref();
    match id {
        "type" | "static" | "virtual" | "abstract" | "in" | "if" | "enum" | "match" | "use" => format!("{}_", id),
        s if s.as_bytes()[0].is_ascii_digit() => format!("_{}", s),
        id => id.replace("-", "_")
    }
}

// SCREAMING_SNAKE_CASE to PascalCase?
fn event_identifier(id: &str) -> String {
    id.into()
}

// no case change, just check for rust primitives
fn typename_s(ty: &str) -> String {
    match ty {
        "str" => "::std::string::String".into(),
        "any" => "::qapi_spec::Any".into(),
        "null" => "()".into(),
        "number" => "f64".into(),
        "int8" => "i8".into(),
        "uint8" => "u8".into(),
        "int16" => "i16".into(),
        "uint16" => "u16".into(),
        "int32" => "i32".into(),
        "uint32" => "u32".into(),
        "int64" => "i64".into(),
        "uint64" => "u64".into(),
        "size" => "u64".into(),
        "int" => "i64".into(),
        ty => ty.into(),
    }
}

fn type_attrs(ty: &spec::Type) -> String {
    if ty.features.is_deprecated() {
        " #[cfg(feature = \"deprecated\")] #[deprecated]".into()
    } else {
        String::new()
    }
}

fn feature_attrs(ty: &spec::Features) -> String {
    if ty.is_deprecated() { " #[deprecated]".into() } else { String::new() }
}

fn typename(ty: &spec::Type) -> String {
    if ty.is_array {
        format!("Vec<{}>", typename_s(&ty.name))
    } else {
        typename_s(&ty.name)
    }
}

fn valuety(value: &spec::Value, pubvis: bool, super_name: &str) -> String {
    // overrides for recursive types:
    let boxed = value.ty.name == super_name;

    let base64 = value.ty.name == "str" && (
        ((super_name == "GuestFileRead" || super_name == "guest-file-write") && value.name == "buf-b64") ||
        (super_name == "guest-set-user-password" && value.name == "password") ||
        (super_name == "GuestExecStatus" && (value.name == "out-data" || value.name == "err-data")) ||
        (super_name == "guest-exec" && value.name == "input-data") ||
        (super_name == "get-win32-socket" && value.name == "info") ||
        (super_name == "SevGuestProperties" && (value.name == "dh-cert-file" || value.name == "session-file")) ||
        (super_name == "SecretCommonProperties" && value.name == "iv")
        // `ringbuf-write`, `ringbuf-read`, `SecretProperties` can't be done because weird enums
    );

    let dict = value.ty.name == "any" && (
        (super_name == "object-add" && value.name == "props") ||
        (super_name == "CpuModelInfo" && value.name == "props")
    );

    // TODO: handle optional Vec<>s specially?

    let ty = typename(&value.ty);
    let (attr, ty) = if base64 {
        let ty = "Vec<u8>".into();
        if value.optional {
            (", with = \"::qapi_spec::base64_opt\"", ty)
        } else {
            (", with = \"::qapi_spec::base64\"", ty)
        }
    } else if boxed {
        ("", format!("Box<{}>", ty))
    } else if dict {
        ("", "::qapi_spec::Dictionary".into())
    } else if super_name == "guest-shutdown" && value.name == "mode" {
        ("", "GuestShutdownMode".into())
    } else {
        ("", ty)
    };

    let (attr, ty) = if value.optional {
        (format!("{}, default, skip_serializing_if = \"Option::is_none\"", attr), format!("Option<{}>", ty))
    } else {
        (attr.into(), ty)
    };

    format!("#[serde(rename = \"{}\"{})]{}\n{}{}: {}",
        value.name,
        attr,
        type_attrs(&value.ty),
        if pubvis { "pub " } else { "" },
        identifier(&value.name),
        ty
    )
}

struct Context<W> {
    includes: Vec<String>,
    included: HashSet<PathBuf>,
    events: Vec<spec::Event>,
    unions: BTreeMap<String, spec::CombinedUnion>,
    enums: BTreeMap<String, spec::Enum>,
    types: BTreeMap<String, spec::Struct>,
    struct_discriminators: BTreeMap<String, String>,
    command_trait: String,
    out: W,
}

impl<W: Write> Context<W> {
    fn new(out: W, command_trait: String) -> Self {
        Context {
            includes: Default::default(),
            included: Default::default(),
            events: Default::default(),
            unions: Default::default(),
            enums: Default::default(),
            types: Default::default(),
            struct_discriminators: Default::default(),
            command_trait,
            out,
        }
    }

    fn process(&mut self, item: spec::Spec) -> io::Result<()> {
        match item {
            Spec::Include(include) => {
                self.includes.push(include.include);
            },
            Spec::Command(v) => {
                let type_id = type_identifier(&v.id);
                match v.data {
                    spec::DataOrType::Type(ref ty) if type_identifier(&ty.name) == type_id => (),
                    ty => {
                        write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]{}
pub struct {}", feature_attrs(&v.features), type_id)?;
                        match ty {
                            spec::DataOrType::Data(ref data) => {
                                writeln!(self.out, " {{")?;
                                for data in &data.fields {
                                    writeln!(self.out, "\t{},", valuety(&data, true, &v.id))?;
                                }
                                if !v.gen {
                                    writeln!(self.out, "
    #[serde(flatten)]
    pub arguments: ::qapi_spec::Dictionary,
")?;
                                }
                                writeln!(self.out, "}}")?;
                            },
                            spec::DataOrType::Type(ref ty) => {
                                let ty_name = type_identifier(&ty.name);
                                writeln!(self.out, "({}pub {});", type_attrs(ty), ty_name)?;
                                writeln!(self.out, "
impl From<{}> for {} {{
    fn from(val: {}) -> Self {{
        Self(val)
    }}
}}
", ty_name, type_id, ty_name)?;
                            },
                        }
                    },
                }

                write!(self.out, "
impl crate::{} for {} {{ }}
impl ::qapi_spec::Command for {} {{
    const NAME: &'static str = \"{}\";
    const ALLOW_OOB: bool = {};

    type Ok = ", self.command_trait, type_id, type_id, v.id, v.allow_oob)?;
                if let Some(ret) = v.returns {
                    writeln!(self.out, "{};", typename(&ret))
                } else {
                    writeln!(self.out, "::qapi_spec::Empty;")
                }?;
                writeln!(self.out, "}}")?;
            },
            Spec::Struct(v) => {
                self.types.insert(v.id.clone(), v);
            },
            Spec::Alternate(v) => {
                write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum {} {{
", type_identifier(&v.id))?;
                for data in &v.data.fields {
                    assert!(!data.optional);
                    let boxed = if data.name == "definition" && data.ty.name == "BlockdevOptions" {
                        true
                    } else {
                        false
                    };
                    let ty = if boxed {
                        format!("Box<{}>", typename(&data.ty))
                    } else {
                        typename(&data.ty)
                    };
                    writeln!(self.out, "\t#[serde(rename = \"{}\")] {}({}),", data.name, type_identifier(&data.name), ty)?;
                }
                writeln!(self.out, "}}")?;
            },
            Spec::Enum(v) => {
                let type_id = type_identifier(&v.id);
                write!(self.out, "
#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum {} {{
", type_id)?;
                for item in &v.data {
                    writeln!(self.out, "\t#[serde(rename = \"{}\")] {},", item, type_identifier(item))?;
                }
                writeln!(self.out, "}}")?;
                writeln!(self.out, "
impl ::core::str::FromStr for {} {{
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {{
        ::qapi_spec::Enum::from_name(s).ok_or(())
    }}
}}

unsafe impl ::qapi_spec::Enum for {} {{
    fn discriminant(&self) -> usize {{ *self as usize }}

    const COUNT: usize = {};
    const VARIANTS: &'static [Self] = &[
", type_id, type_id, v.data.len())?;
                for item in &v.data {
                    writeln!(self.out, "{}::{},", type_id, type_identifier(item))?;
                }
                writeln!(self.out, "
    ];
    const NAMES: &'static [&'static str] = &[
")?;
                for item in &v.data {
                    writeln!(self.out, "\"{}\",", item)?;
                }
                writeln!(self.out, "
    ];
}}")?;
                self.enums.insert(v.id.clone(), v);
            },
            Spec::Event(v) => {
                write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize{})]
", if v.data.is_empty() { ", Default" } else { "" })?;
                if let spec::DataOrType::Type(..) = v.data {
                    writeln!(self.out, "#[serde(transparent)]")?;
                    writeln!(self.out, "#[repr(transparent)]")?;
                }
                writeln!(self.out, "pub struct {} {{", event_identifier(&v.id))?;
                match v.data {
                    spec::DataOrType::Type(ref ty) => {
                        let data = spec::Value {
                            name: "data".into(),
                            ty: ty.clone(),
                            optional: false,
                        };
                        writeln!(self.out, "{},", valuety(&data, true, &v.id))?
                    },
                    spec::DataOrType::Data(ref data) => for item in &data.fields {
                        writeln!(self.out, "{},", valuety(item, true, &v.id))?;
                    },
                }
                writeln!(self.out, "}}")?;
                writeln!(self.out, "
impl ::qapi_spec::Event for {} {{
    const NAME: &'static str = \"{}\";
}}", event_identifier(&v.id), v.id)?;
                self.events.push(v);
            },
            Spec::Union(v) => {
                write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = \"{}\")]
pub enum {} {{
", if let Some(ref tag) = v.discriminator { tag } else { "type" }, type_identifier(&v.id))?;
                for data in &v.data.fields {
                    writeln!(self.out, "\t#[serde(rename = \"{}\")]\n\t{} {{ data: {} }},", data.name, type_identifier(&data.name), typename(&data.ty))?;
                }
                writeln!(self.out, "}}")?;
            },
            Spec::CombinedUnion(v) => {
                self.unions.insert(v.id.clone(), v);
            },
            Spec::PragmaWhitelist { .. } => (),
            Spec::PragmaExceptions { .. } => (),
            Spec::PragmaDocRequired { .. } => (),
        }

        Ok(())
    }

    fn process_structs(&mut self) -> io::Result<()> {
        for (id, discrim) in &self.struct_discriminators {
            let ty = self.types.get_mut(id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("could not find qapi type {}", id)))?;
            let fields = replace(&mut ty.data.fields, Vec::new());
            ty.data.fields = fields.into_iter().filter(|base| &base.name != discrim).collect();
        }

        for v in self.types.values() {
            let struct_id = type_identifier(&v.id);
            write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize{})]{}{}
pub struct {} {{
", if v.is_empty() { ", Default" } else { "" }, if v.wrapper_type().is_some() { "#[repr(transparent)]" } else { "" }, feature_attrs(&v.features), struct_id)?;
            match v.base {
                spec::DataOrType::Data(ref data) => for base in &data.fields {
                    writeln!(self.out, "{},", valuety(base, true, &v.id))?;
                },
                spec::DataOrType::Type(ref ty) => {
                    let base = spec::Value {
                        name: "base".into(),
                        ty: ty.clone(),
                        optional: false,
                    };
                    writeln!(self.out, "#[serde(flatten)]\n{},", valuety(&base, true, &v.id))?;
                },
            }
            for item in &v.data.fields {
                writeln!(self.out, "{},", valuety(item, true, &v.id))?;
            }
            writeln!(self.out, "}}")?;

            let basetype = match v.data.is_empty() {
                true => match v.base {
                    spec::DataOrType::Type(ref ty) => Some(spec::Value::new("base", ty.clone())),
                    spec::DataOrType::Data(ref data) => data.newtype().cloned(),
                },
                false => None,
            };
            let newtype = v.newtype();
            let wrapper = v.wrapper_type();
            if let Some(field) = v.newtype().or(basetype.as_ref()) {
                let field_ty = typename(&field.ty);
                let field_name = identifier(&field.name);
                let into = if field.optional { ".into()" } else { "" };
                let deprecated_primary = field.ty.features.is_deprecated();
                if deprecated_primary {
                    write!(self.out, "\n#[cfg(feature = \"deprecated\")]")?;
                }
                write!(self.out, "
impl<T: Into<{}>> From<T> for {} {{
    fn from(val: T) -> Self {{
        Self {{
            {}: val.into(){},
", field_ty, struct_id, field_name, into)?;
                if newtype.is_none() {
                    for field in &v.data.fields {
                        let cfg = if field.ty.features.is_deprecated() { "#[cfg(feature = \"deprecated\")] " } else { "" };
                        writeln!(self.out, "{}{}: Default::default(),", cfg, identifier(&field.name))?;
                    }
                }
                write!(self.out, "
        }}
    }}
}}")?;
                if !field.optional {
                    if deprecated_primary {
                        write!(self.out, "\n#[cfg(feature = \"deprecated\")]")?;
                    }
                    write!(self.out, "
    impl AsRef<{}> for {} {{
        fn as_ref(&self) -> &{} {{
            &self.{}
        }}
    }}", field_ty, struct_id, field_ty, field_name)?;
                }
            }
            if let Some(field) = wrapper {
                let field_ty = typename(&field.ty);
                let field_name = identifier(&field.name);
                let deprecated_wrapper = field.ty.features.is_deprecated();
                if deprecated_wrapper {
                    write!(self.out, "\n#[cfg(feature = \"deprecated\")]")?;
                }
                write!(self.out, "
impl ::std::ops::Deref for {} {{
    type Target = {};

    fn deref(&self) -> &Self::Target {{
        &self.{}
    }}
}}", struct_id, field_ty, field_name)?;
                if deprecated_wrapper {
                    write!(self.out, "\n#[cfg(feature = \"deprecated\")]")?;
                }
                write!(self.out, "
impl {} {{
    pub fn into_inner(self) -> {} {{
        self.{}
    }}
}}", struct_id, field_ty, field_name)?;
            }
        }

        Ok(())
    }

    fn process_unions(&mut self) -> io::Result<()> {
        for u in self.unions.values() {
            let discrim = u.discriminator.as_ref().map(|s| &s[..]).unwrap_or("type");
            let type_id = type_identifier(&u.id);
            write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = \"{}\")]
pub enum {} {{
", discrim, type_id)?;

            let (create_base, base, fields, enums) = match &u.base {
                spec::DataOrType::Data(data) if data.fields.len() > 2 => (true, Some(spec::Value {
                    name: "base".into(),
                    ty: spec::Type {
                        name: format!("{}Base", type_id),
                        is_array: false,
                        conditional: None,
                        features: Default::default(),
                    },
                    optional: false,
                }), &data.fields, &self.enums),
                spec::DataOrType::Data(data) => (false, data.fields.iter()
                    .find(|f| f.name != discrim).cloned(), &data.fields, &self.enums),
                spec::DataOrType::Type(ty) => {
                    let base = spec::Value {
                        name: "base".into(),
                        ty: ty.clone(),
                        optional: false,
                    };

                    let enums = &self.enums;
                    let ty = self.types.get_mut(&ty.name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("could not find qapi type {}", ty.name)))?;
                    for field in &ty.data.fields {
                        if field.name == discrim {
                            self.struct_discriminators.insert(ty.id.clone(), field.name.clone());
                        }
                    }
                    (false, if ty.data.fields.len() <= 1 { None } else { Some(base) }, &ty.data.fields, enums)
                },
            };
            let base_fields = fields.iter().filter(|f| f.name != discrim);

            let discrim_ty = fields.iter().find(|f| f.name == discrim).map(|f| &f.ty);
            let discrim_ty = match discrim_ty {
                Some(ty) => ty,
                None => panic!("missing discriminator type for {}", u.id),
            };
            let discrim_enum = match enums.get(&discrim_ty.name) {
                Some(e) => e,
                None => panic!("missing discriminator enum type {}", discrim_ty.name),
            };

            let variants: Vec<_> = u.data.fields.iter().map(|f|
                (discrim_enum.data.iter().find(|v| f.name == v.as_ref()).expect("discriminator"), Some(f))
            ).collect();
            let variants: Vec<_> = variants.iter().copied().chain(
                discrim_enum.data.iter()
                    .filter(|v| !variants.iter().any(|(vf, _)| vf.as_ref() == v.as_ref()))
                    .map(|v| (v, None))
            ).collect();
            for &(variant_name, variant) in &variants {
                if let Some(variant) = variant {
                    assert!(!variant.optional);
                    assert!(!variant.ty.is_array);
                }

                write!(self.out, "\t#[serde(rename = \"{}\")]\n\t{}", variant_name, type_identifier(&variant_name))?;

                let field = variant.map(|variant| spec::Value {
                    name: variant_name.to_string().clone(),
                    ty: variant.ty.clone(),
                    optional: false,
                });
                match (&base, &field) {
                    (Some(base), Some(field)) => {
                        writeln!(self.out, " {{")?;
                        writeln!(self.out, "\t\t{}{},",
                            if base.name == "base" { "#[serde(flatten)] " } else { "" },
                            valuety(&base, false, &u.id)
                        )?;
                        writeln!(self.out, "\t\t#[serde(flatten)] {},", valuety(&field, false, &u.id))?;
                        writeln!(self.out, "\t}},")?;
                    },
                    (Some(field), None) | (None, Some(field)) =>
                        writeln!(self.out, "({}),", typename(&field.ty))?,
                    (None, None) =>
                        writeln!(self.out, ",")?,
                }
            }
            writeln!(self.out, "}}")?;

            if create_base {
                write!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct {} {{
", base.as_ref().unwrap().ty.name)?;
                for field in base_fields.clone() {
                    writeln!(self.out, "\t{},", valuety(&field, true, &u.id))?;
                }
                writeln!(self.out, "}}")?;
            }

            write!(self.out, "
impl {} {{
    pub fn {}(&self) -> {} {{
        match *self {{
", type_identifier(&u.id), identifier(&discrim), type_identifier(&discrim_ty.name))?;
            for &(variant_name, _) in &variants {
                writeln!(self.out, "
            {}::{} {{ .. }} => {}::{},", type_identifier(&u.id), type_identifier(&variant_name), type_identifier(&discrim_ty.name), type_identifier(&variant_name))?;
            }
            writeln!(self.out, "
        }}
    }}
}}")?;

            let mut duptypes = HashSet::new();
            let mut dups = HashSet::new();
            for variant in &u.data.fields {
                if duptypes.contains(&&variant.ty.name) {
                    dups.insert(&variant.ty.name);
                } else {
                    duptypes.insert(&variant.ty.name);
                }
            }
            for variant in &u.data.fields {
                if dups.contains(&&variant.ty.name) {
                    continue
                }
                let variant_ty = typename(&variant.ty);
                let variant_name = type_identifier(&variant.name);
                match &base {
                    None => {
                        write!(self.out, "
impl From<{}> for {} {{
    fn from(val: {}) -> Self {{
        Self::{}(val)
    }}
}}
", variant_ty, type_id, variant_ty, variant_name)?;
                        let ty = self.types.get(&variant.ty.name)
                            .map(|ty| ty.wrapper_type())
                            .or_else(|| self.unions.get(&variant.ty.name)
                                .map(|_e| None)
                            )
                            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("could not find qapi type {}, needed by {}", variant.ty.name, u.id)))?;
                        if let Some(newtype) = ty {
                            let newtype_ty = typename(&newtype.ty);
                            write!(self.out, "
impl From<{}> for {} {{
    fn from(val: {}) -> Self {{
        Self::{}({}::from(val))
    }}
}}
", newtype_ty, type_id, newtype_ty, variant_name, variant_ty)?;
                        }
                    },
                    Some(base) => {
                        let base_ty = typename(&base.ty);
                        let boxed = type_id == base_ty;
                        let base_into = match (base.optional, boxed) {
                            (false, false) => "val.1",
                            (false, true) | (true, false) => "val.1.into()",
                            (true, true) => "Some(Box::new(val.1))",
                        };
                        write!(self.out, "
impl From<({}, {})> for {} {{
    fn from(val: ({}, {})) -> Self {{
        Self::{} {{
            {}: val.0,
            {}: {},
", variant_ty, base_ty, type_id, variant_ty, base_ty, type_identifier(&variant.name), identifier(&variant.name), identifier(&base.name), base_into)?;
                        write!(self.out, "
        }}
    }}
}}
")?;
                    },
                }
            }
        }

        Ok(())
    }

    fn process_events(&mut self) -> io::Result<()> {
        writeln!(self.out, "
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = \"event\")]
pub enum Event {{")?;
        for event in &self.events {
            let id = event_identifier(&event.id);
            writeln!(self.out, "\t#[serde(rename = \"{}\")] {} {{
        {} data: {},
        timestamp: ::qapi_spec::Timestamp,
    }},", event.id, id, if event.data.is_empty() { "#[serde(default)] " } else { "" }, id)?;
        }
        writeln!(self.out, "}}")?;

        writeln!(self.out, "
impl Event {{
    pub fn timestamp(&self) -> ::qapi_spec::Timestamp {{
        match *self {{")?;
        for event in &self.events {
            writeln!(self.out, "Event::{} {{ timestamp, .. }} => timestamp,", event_identifier(&event.id))?;
        }
        writeln!(self.out, "
        }}
    }}
}}")?;
        Ok(())
    }
}

fn include<W: Write>(context: &mut Context<W>, repo: &mut QemuFileRepo, path: &str) -> io::Result<()> {
    let include_path = repo.context().join(path);
    if context.included.contains(&include_path) {
        return Ok(())
    }
    context.included.insert(include_path);

    let (mut repo, str) = repo.include(path)?;
    for item in Parser::from_string(Parser::strip_comments(&str)) {
        context.process(item?)?;
    }

    while !context.includes.is_empty() {
        let includes: Vec<_> = context.includes.drain(..).collect();

        for inc in includes {
            include(context, &mut repo, &inc)?;
        }
    }

    Ok(())
}

pub fn codegen<S: AsRef<Path>, O: AsRef<Path>>(schema_path: S, out_path: O, command_trait: String) -> io::Result<HashSet<PathBuf>> {
    let mut repo = QemuFileRepo::new(schema_path.as_ref());
    {
        let mut context = Context::new(File::create(out_path)?, command_trait);
        include(&mut context, &mut repo, "qapi-schema.json")?;
        context.process_unions()?;
        context.process_structs()?;
        context.process_events()?;
        Ok(context.included)
    }
}
