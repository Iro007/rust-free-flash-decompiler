//! Shared, lazy script discovery for disassembly, export and source recovery.
use crate::{RffdError, SwfIndex, avm1, disassemble_abc, disassemble_avm1};
use swf::Tag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vm {
    Avm1,
    Avm2,
}

#[derive(Debug)]
pub struct Script<'a> {
    pub vm: Vm,
    pub version: u8,
    pub tag_index: usize,
    /// A unique, filesystem-safe name within this movie.
    pub stem: String,
    pub trigger: Option<String>,
    pub data: &'a [u8],
}

impl Script<'_> {
    pub fn label(&self) -> String {
        match &self.trigger {
            Some(trigger) => format!("{} [on {trigger}]", self.stem),
            None => self.stem.clone(),
        }
    }

    pub fn pcode(&self) -> (String, usize) {
        match self.vm {
            Vm::Avm1 => {
                let result = disassemble_avm1(self.data, self.version, &self.label());
                (result.to_pcode_text(), result.error_count())
            }
            Vm::Avm2 => {
                let result = disassemble_abc(self.data, &self.label());
                (result.to_pcode_text(), result.error_count())
            }
        }
    }
}

pub fn is_script_tag(code: u16) -> bool {
    matches!(code, 7 | 12 | 26 | 34 | 39 | 59 | 70 | 72 | 82 | 94)
}

impl SwfIndex {
    pub fn scripts_at(&self, index: usize) -> Result<Vec<Script<'_>>, RffdError> {
        let mut result = Vec::new();
        if self
            .tags()
            .get(index)
            .is_some_and(|t| !is_script_tag(t.code))
        {
            return Ok(result);
        }
        let tag = self.decode_tag(index)?;
        collect(&tag, self.header().version, index, "", &mut result)?;
        Ok(result)
    }

    pub fn scripts(&self) -> impl Iterator<Item = Result<Script<'_>, RffdError>> {
        self.tags()
            .iter()
            .filter(|tag| is_script_tag(tag.code))
            .flat_map(|tag| match self.scripts_at(tag.index) {
                Ok(scripts) => scripts.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(e) => vec![Err(e)],
            })
    }
}

pub(crate) fn collect<'a>(
    tag: &Tag<'a>,
    version: u8,
    index: usize,
    context: &str,
    out: &mut Vec<Script<'a>>,
) -> Result<(), RffdError> {
    let mut add = |vm, name: String, trigger, data| -> Result<(), RffdError> {
        if out.len() >= 65_536 {
            return Err(RffdError::Limit("script count in tag"));
        }
        let stem = if context.is_empty() {
            name
        } else {
            format!("{}_{}_{}", context, out.len(), name)
        };
        out.push(Script {
            vm,
            version,
            tag_index: index,
            stem,
            trigger,
            data,
        });
        Ok(())
    };
    match tag {
        Tag::DoAbc(bytes) => add(Vm::Avm2, format!("doabc_tag{index}"), None, *bytes)?,
        Tag::DoAbc2(abc) => {
            let name: String = abc
                .name
                .to_str_lossy(swf::UTF_8)
                .chars()
                .take(64)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let mut stem = format!("doabc2_tag{index}");
            if !name.is_empty() {
                stem.push('_');
                stem.push_str(&name);
            }
            add(Vm::Avm2, stem, None, abc.data)?;
        }
        Tag::DoAction(data) => add(Vm::Avm1, format!("doaction_tag{index}"), None, *data)?,
        Tag::DoInitAction { id, action_data } => {
            add(
                Vm::Avm1,
                format!("doinitaction_{id}_tag{index}"),
                None,
                *action_data,
            )?;
        }
        Tag::DefineButton(button) | Tag::DefineButton2(button) => {
            for (i, action) in button.actions.iter().enumerate() {
                if !action.action_data.is_empty() {
                    add(
                        Vm::Avm1,
                        format!("button_{}_tag{index}_action{i}", button.id),
                        Some(avm1::format_button_action_trigger(action)),
                        action.action_data,
                    )?;
                }
            }
        }
        Tag::PlaceObject(place) => {
            for (i, action) in place
                .clip_actions
                .iter()
                .flat_map(|a| &a.records)
                .enumerate()
            {
                if !action.action_data.is_empty() {
                    add(
                        Vm::Avm1,
                        format!("clipaction_tag{index}_depth{}_{i}", place.depth),
                        Some(avm1::format_clip_action_trigger(action)),
                        action.action_data,
                    )?;
                }
            }
        }
        Tag::DefineSprite(sprite) => {
            let mut frame = 1;
            for (j, sub) in sprite.tags.iter().enumerate() {
                if matches!(sub, Tag::ShowFrame) {
                    frame += 1;
                    continue;
                }
                let prefix = format!("sprite_{}_frame{frame}_sub{j}", sprite.id);
                collect(sub, version, index, &prefix, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}
