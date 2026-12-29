// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a domain definition gives a machine of this host, in lines an admin
//! can read before the machine is defined.
//!
//! The definition comes out of a backup, so whoever could write the backup
//! may have written it: it can hand the machine any disk, folder or device
//! of the host. Everything in it that reaches the host is therefore shown,
//! and what cannot be shown faithfully is refused.

use std::{collections::BTreeSet, convert::Infallible, fmt, str::FromStr};

use shared::host_policy::is_within;

/// Why a definition is not shown, and so not defined.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DescribeError {
    #[error("the definition holds control characters")]
    Control,
    #[error("the definition holds a comment, a document type or a processing instruction")]
    Declaration,
    #[error("the definition uses the entity &{0};, which this command does not show")]
    Entity(String),
    #[error("the definition is not well-formed: {0}")]
    Malformed(&'static str),
}

/// A top-level element of a definition, as far as what it can reach on the
/// host goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    /// Sizes, names and tunables: nothing of the host.
    Plain,
    /// The machine's devices, each shown with a line of its own.
    Devices,
    /// Anything else, shown whole.
    Shown,
}

impl FromStr for Section {
    type Err = Infallible;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Ok(match name {
            "devices" => Self::Devices,
            "name" | "uuid" | "genid" | "title" | "description" | "metadata" | "memory"
            | "currentMemory" | "maxMemory" | "vcpu" | "vcpus" | "iothreads" | "iothreadids"
            | "cputune" | "numatune" | "blkiotune" | "memtune" | "resource" | "cpu"
            | "features" | "clock" | "pm" | "on_poweroff" | "on_reboot" | "on_crash"
            | "on_lockfailure" => Self::Plain,
            _ => Self::Shown,
        })
    }
}

/// A device, as far as what it hands the machine goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    /// A disk, which reads whatever its sources name.
    Disk,
    /// A device or folder of the host itself.
    OfTheHost,
    /// Anything else.
    Other,
}

impl FromStr for Device {
    type Err = Infallible;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Ok(match name {
            "disk" => Self::Disk,
            "hostdev" | "filesystem" | "redirdev" | "smartcard" | "lease" | "shmem" => {
                Self::OfTheHost
            }
            _ => Self::Other,
        })
    }
}

/// One element, with its attributes and the text directly in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    text: String,
    children: Vec<Element>,
}

impl fmt::Display for Element {
    /// The element and everything in it, on one line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        for (name, value) in &self.attributes {
            write!(f, " {name}={value:?}")?;
        }
        let text = self.text.trim();
        if !text.is_empty() {
            write!(f, " {text:?}")?;
        }
        if !self.children.is_empty() {
            f.write_str(" {")?;
            for (index, child) in self.children.iter().enumerate() {
                let separator = if index == 0 { " " } else { "; " };
                write!(f, "{separator}{child}")?;
            }
            f.write_str(" }")?;
        }
        Ok(())
    }
}

/// Reads the definition's elements. It knows just the XML libvirt writes and
/// refuses the rest, so that what is shown is what libvirt reads.
fn parse(definition: &str) -> Result<Element, DescribeError> {
    if definition
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
    {
        return Err(DescribeError::Control);
    }
    // The element being read, and those it is in, outermost first.
    let mut current = Element::default();
    let mut around: Vec<Element> = Vec::new();
    let mut rest = definition;
    while let Some((text, tail)) = rest.split_once('<') {
        current.text.push_str(&unescape(text)?);
        if tail.starts_with(['!', '?']) {
            return Err(DescribeError::Declaration);
        }
        let end = tag_end(tail).ok_or(DescribeError::Malformed("a tag has no end"))?;
        let (tag, after) = tail.split_at(end);
        rest = after.strip_prefix('>').unwrap_or(after);
        if let Some(name) = tag.strip_prefix('/') {
            let parent = around
                .pop()
                .ok_or(DescribeError::Malformed("an element is closed twice"))?;
            if current.name != name.trim_end() {
                return Err(DescribeError::Malformed("an element is never closed"));
            }
            let closed = std::mem::replace(&mut current, parent);
            current.children.push(closed);
            continue;
        }
        let (tag, empty) = tag
            .strip_suffix('/')
            .map_or((tag, false), |tag| (tag, true));
        let element = parse_tag(tag)?;
        if empty {
            current.children.push(element);
        } else {
            around.push(std::mem::replace(&mut current, element));
        }
    }
    if !around.is_empty() {
        return Err(DescribeError::Malformed("an element is never closed"));
    }
    let [domain]: [Element; 1] = current
        .children
        .try_into()
        .map_err(|_| DescribeError::Malformed("it is not one element"))?;
    Ok(domain)
}

/// Where the tag that `text` starts in ends: at the first `>` outside
/// quotes.
fn tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    text.char_indices().find_map(|(at, c)| {
        match quote {
            Some(open) if c == open => quote = None,
            None if matches!(c, '\'' | '"') => quote = Some(c),
            None if c == '>' => return Some(at),
            Some(_) | None => {}
        }
        None
    })
}

/// Reads a tag's name and attributes.
fn parse_tag(tag: &str) -> Result<Element, DescribeError> {
    let (name, mut rest) = tag
        .split_once(char::is_whitespace)
        .map_or((tag, ""), |(name, rest)| (name, rest.trim_start()));
    if !is_name(name) {
        return Err(DescribeError::Malformed("a tag has no name"));
    }
    let malformed = DescribeError::Malformed("an attribute has no quoted value");
    let mut attributes = Vec::new();
    while !rest.is_empty() {
        let (key, tail) = rest.split_once('=').ok_or_else(|| malformed.clone())?;
        let tail = tail.trim_start();
        let quote = tail
            .chars()
            .next()
            .filter(|c| matches!(c, '\'' | '"'))
            .ok_or_else(|| malformed.clone())?;
        let (value, tail) = tail
            .get(1..)
            .and_then(|tail| tail.split_once(quote))
            .ok_or_else(|| malformed.clone())?;
        if !is_name(key.trim_end()) {
            return Err(DescribeError::Malformed("an attribute has no name"));
        }
        attributes.push((key.trim_end().to_owned(), unescape(value)?));
        rest = tail.trim_start();
    }
    Ok(Element {
        name: name.to_owned(),
        attributes,
        ..Element::default()
    })
}

/// Whether `name` is an element or attribute name as libvirt writes them.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.'))
}

/// The character one of the entities XML itself defines stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entity(char);

impl FromStr for Entity {
    type Err = DescribeError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Ok(Self(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            other => return Err(DescribeError::Entity(other.to_owned())),
        }))
    }
}

/// `text` with the entities XML itself defines replaced. libvirt writes no
/// other; one that spells a character by its number could hide what it says.
fn unescape(text: &str) -> Result<String, DescribeError> {
    let mut parts = text.split('&');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (entity, tail) = part
            .split_once(';')
            .ok_or(DescribeError::Malformed("an & starts no entity"))?;
        let Entity(character) = entity.parse()?;
        plain.push(character);
        plain.push_str(tail);
    }
    Ok(plain)
}

/// The attributes and texts in `element` that name something: all of them
/// that hold a path or an address.
fn names_in(element: &Element) -> Vec<&str> {
    let mut found = Vec::new();
    let mut pending = vec![element];
    while let Some(element) = pending.pop() {
        found.extend(
            element
                .attributes
                .iter()
                .map(|(_, value)| value.as_str())
                .chain(std::iter::once(element.text.trim()))
                .filter(|value| value.contains(['/', ':'])),
        );
        pending.extend(&element.children);
    }
    found
}

/// The sources of a disk: everything its `source` elements say, at any depth.
fn sources_in(disk: &Element) -> Vec<&Element> {
    let mut found = Vec::new();
    let mut pending: Vec<&Element> = disk.children.iter().collect();
    while let Some(element) = pending.pop() {
        if Tag::from(element.name.as_str()) == Tag::Source {
            found.push(element);
        }
        pending.extend(&element.children);
    }
    found
}

/// The one element of a disk that says what it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Source,
    Other,
}

impl From<&str> for Tag {
    fn from(name: &str) -> Self {
        match name {
            "source" => Self::Source,
            _ => Self::Other,
        }
    }
}

/// What an admin is shown of `definition`: a line for each device and for
/// each other setting that can reach the host, those marked with `!` that
/// use something of this host other than the `restored` files.
pub fn describe(
    definition: &str,
    restored: &BTreeSet<String>,
) -> Result<Vec<String>, DescribeError> {
    let domain = parse(definition)?;
    let is_restored = |name: &str| restored.contains(name);
    // The programs and firmware a host installs under /usr are the same for
    // every machine, and only root can put anything there.
    let names_a_file = |element: &Element| {
        names_in(element)
            .into_iter()
            .any(|name| name.starts_with('/') && !is_within(name, "/usr") && !is_restored(name))
    };
    let mut lines = Vec::new();
    // The attributes of the domain itself say what runs it.
    let itself = Element {
        name: domain.name.clone(),
        attributes: domain.attributes.clone(),
        ..Element::default()
    };
    lines.push(format!("  {itself}"));
    for element in &domain.children {
        match Section::from_str(&element.name).unwrap_or(Section::Shown) {
            Section::Plain => {}
            Section::Shown => lines.push(format!("{} {element}", mark(names_a_file(element)))),
            Section::Devices => lines.extend(element.children.iter().map(|device| {
                let foreign = match Device::from_str(&device.name).unwrap_or(Device::Other) {
                    Device::Disk => sources_in(device).into_iter().any(|source| {
                        !source
                            .attributes
                            .iter()
                            .any(|(_, value)| is_restored(value))
                            || names_in(source).into_iter().any(|name| !is_restored(name))
                    }),
                    Device::OfTheHost => true,
                    Device::Other => names_a_file(device),
                };
                format!("{} {device}", mark(foreign))
            })),
        }
    }
    Ok(lines)
}

const fn mark(foreign: bool) -> char {
    if foreign { '!' } else { ' ' }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "/images/web02-vda.qcow2";

    fn shown(devices: &str) -> Result<Vec<String>, DescribeError> {
        let definition = format!(
            "<domain type='kvm'>\n  <name>web02</name>\n  \
             <devices>{devices}</devices>\n</domain>\n"
        );
        describe(&definition, &BTreeSet::from([IMAGE.to_owned()]))
    }

    /// The marks of the devices, one character each.
    fn marks(devices: &str) -> String {
        shown(devices)
            .unwrap()
            .iter()
            .skip(1)
            .filter_map(|line| line.chars().next())
            .collect()
    }

    #[test]
    fn every_device_has_a_line_and_foreign_ones_are_marked() {
        let lines = shown(&format!(
            "<disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source \
             file='{IMAGE}'/><target dev='vda'/></disk><disk type='block'><source \
             dev='/dev/sda'/><target dev='vdb'/></disk><interface type='bridge'><source \
             bridge='br0'/></interface>"
        ))
        .unwrap();

        assert_eq!(
            lines,
            [
                "  domain type=\"kvm\"".to_owned(),
                format!(
                    "  disk type=\"file\" device=\"disk\" {{ driver name=\"qemu\" type=\"qcow2\"; \
                     source file=\"{IMAGE}\"; target dev=\"vda\" }}"
                ),
                "! disk type=\"block\" { source dev=\"/dev/sda\"; target dev=\"vdb\" }".to_owned(),
                "  interface type=\"bridge\" { source bridge=\"br0\" }".to_owned(),
            ]
        );
    }

    #[test]
    fn a_disk_is_marked_whatever_way_it_names_something_else() {
        assert_eq!(
            marks("<disk device='cdrom'><target dev='sda'/></disk>"),
            " "
        );
        for source in [
            "<source file='/etc/shadow'/>",
            "<source protocol='nbd' name='disk'><host name='h'/></source>",
            "<source pool='default' volume='web01'/>",
            "<source file='/images/web02-vda.qcow2'><dataStore type='file'><source \
             file='/etc/shadow'/></dataStore></source>",
            "<source file='/images/web02-vda.qcow2' startupPolicy='/dev/sda'/>",
            "<source file='/images/web02-vda.qcow2'/><backingStore type='file'><source \
             file='/dev/sda'/></backingStore>",
        ] {
            assert_eq!(marks(&format!("<disk>{source}</disk>")), "!", "{source}");
        }
        assert_eq!(
            marks("<hostdev mode='subsystem'/><filesystem type='mount'/><video/>"),
            "!! "
        );
        assert_eq!(
            marks(
                "<emulator>/usr/bin/qemu-system-x86_64</emulator><emulator>/tmp/qemu</\
                 emulator><serial type='file'><source path='/etc/cron.d/x'/></serial>"
            ),
            " !!"
        );
    }

    #[test]
    fn settings_outside_the_devices_that_reach_the_host_are_shown() {
        let lines = describe(
            "<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
               <memory unit='KiB'>1024</memory>
               <os><type>hvm</type><nvram>/images/web02-nvram.fd</nvram></os>
               <os><kernel>/boot/vmlinuz</kernel></os>
               <qemu:commandline><qemu:arg value='-drive'/></qemu:commandline>
             </domain>",
            &BTreeSet::from(["/images/web02-nvram.fd".to_owned()]),
        )
        .unwrap();

        let text = lines.join("\n");
        assert!(!text.contains("1024"), "{text}");
        assert!(
            text.contains("\n  os { type \"hvm\"; nvram \"/images/web02-nvram.fd\" }"),
            "{text}"
        );
        assert!(
            text.contains("\n! os { kernel \"/boot/vmlinuz\" }"),
            "{text}"
        );
        assert!(
            text.contains("qemu:commandline { qemu:arg value=\"-drive\" }"),
            "{text}"
        );
    }

    #[test]
    fn what_could_hide_something_is_refused() {
        for (devices, expected) in [
            ("<!-- <disk/> -->", DescribeError::Declaration),
            ("<?x?>", DescribeError::Declaration),
            ("<![CDATA[x]]>", DescribeError::Declaration),
            ("<disk a='\u{1b}[2K'/>", DescribeError::Control),
            (
                "<disk a='&#47;etc'/>",
                DescribeError::Entity("#47".to_owned()),
            ),
        ] {
            assert_eq!(shown(devices), Err(expected), "{devices}");
        }
    }

    #[test]
    fn a_definition_that_is_not_well_formed_is_refused() {
        for text in [
            "",
            "text",
            "<a>",
            "<a></b>",
            "</a>",
            "<a",
            "<a/><b/>",
            "<a b></a>",
            "<a b=c/>",
            "<a b='c/>",
            "<a b='c'",
            "< a/>",
            "<a\u{202e}/>",
            "<a b\u{202e}='c'/>",
            "<a b='&amp'/>",
            "<a>&</a>",
        ] {
            let parsed = parse(text);
            assert!(
                matches!(parsed, Err(DescribeError::Malformed(_))),
                "{text}: {parsed:?}"
            );
        }
        let parsed = parse("<a b = \"1>2\" c='&lt;&gt;&amp;&quot;&apos;' >x</a >").unwrap();
        assert_eq!(parsed.to_string(), "a b=\"1>2\" c=\"<>&\\\"'\" \"x\"");
    }
}
