//! What someone on a Windows PC would use instead. Explorer first: its
//! copies and deletes go through the shell's `IFileOperation` and its
//! listings through the shell's items, called here with every dialog off,
//! so these rows are Explorer's engine without its window. Then `robocopy`
//! and `xcopy` for a copy, each copying links as links as Monodrive does,
//! `dir` and PowerShell for a listing, and `rd` for getting a folder out of
//! the way.

use super::{Copy, List, Remove, VOLUME, io, lines, process};
use crate::measure::{self, Sample};
use crate::suites::core::{detach as detach_image, vhdx};
use crate::suites::delete_fixture;
use crate::tree::{Kind, Node};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_UI, FOFX_RECYCLEONDELETE,
    FileOperation, IEnumShellItems, IFileOperation, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::{HSTRING, PCWSTR};

const IMAGE: &str = "trash.vhdx";

/// The Recycle Bin's own volume: an NTFS VHDX mounted in the fixture, at no
/// drive letter. The shell recycles on a volume only into a Recycle Bin it
/// made itself, and deletes for good once Monodrive has made the folder, so
/// it recycles a file here first.
pub(super) fn attach(fixture: &Path) -> Result<(), String> {
    let volume = fixture.join(VOLUME);
    std::fs::create_dir(&volume).map_err(io(&volume))?;
    vhdx(
        &fixture.join(IMAGE),
        "MDBenchCompare",
        &format!("mount=\"{}\"", volume.display()),
    )?;
    let first = volume.join("recycled.txt");
    std::fs::write(&first, "").map_err(io(&first))?;
    recycle(&first)?;
    match empty(&volume)? {
        1 => Ok(()),
        items => Err(format!(
            "{}: the shell left {items} items in the Recycle Bin of the suite's disk image, not 1",
            first.display()
        )),
    }
}

pub(super) fn detach(fixture: &Path) -> Result<(), String> {
    detach_image(&fixture.join(IMAGE))
}

/// `nodes` without the links that lead to no file. Explorer copies what a
/// link leads to, and gives the whole copy up at one it can't follow.
pub(super) fn followable(nodes: Vec<Node>) -> Vec<Node> {
    let mut with_files = HashSet::new();
    let followed = |node: &Node| {
        let folder = node.path.parent().map(Path::to_path_buf);
        match node.kind {
            Kind::Folder => true,
            Kind::File(_) => {
                with_files.insert(folder);
                true
            }
            Kind::Link => with_files.contains(&folder),
        }
    };
    nodes.into_iter().filter(followed).collect()
}

/// Runs `work` on a thread of its own in a single-threaded apartment, which
/// the shell's objects need. What `work` makes is gone before the apartment
/// is.
fn in_apartment<T: Send>(
    work: impl FnOnce() -> windows::core::Result<T> + Send,
) -> Result<T, String> {
    let on_thread = || {
        // SAFETY: undone below, on this thread, once it succeeded.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
            .ok()
            .map_err(|e| e.to_string())?;
        let done = work().map_err(|e| e.to_string());
        // SAFETY: pairs with the CoInitializeEx above.
        unsafe { CoUninitialize() };
        done
    };
    std::thread::scope(|scope| scope.spawn(on_thread).join())
        .map_err(|_| "the shell's thread panicked".to_string())?
}

fn item(path: &Path) -> windows::core::Result<IShellItem> {
    // SAFETY: a NUL-terminated path, and no bind context.
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
}

/// An operation as Explorer starts one, which keeps what Undo needs, but
/// asking and showing nothing.
fn operation(more: FILEOPERATION_FLAGS) -> windows::core::Result<IFileOperation> {
    // SAFETY: the shell's own class, made in this thread's apartment.
    let operation: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
    // SAFETY: flags the interface documents.
    unsafe { operation.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | more) }?;
    Ok(operation)
}

/// Runs what `operation` was told to do. One it gave up on partway reports
/// success, so that's asked too.
fn perform(operation: &IFileOperation) -> windows::core::Result<()> {
    // SAFETY: no arguments; both return when the work is done.
    unsafe {
        operation.PerformOperations()?;
        if operation.GetAnyOperationsAborted()?.as_bool() {
            return Err(E_ABORT.into());
        }
    }
    Ok(())
}

fn explorer_copy(tree: &Path, into: &Path) -> Result<Sample, String> {
    let (sample, done) = measure::here(|| {
        in_apartment(|| {
            let operation = operation(FILEOPERATION_FLAGS(0))?;
            // SAFETY: two live shell items, the source's own name, and no sink.
            unsafe { operation.CopyItem(&item(tree)?, &item(into)?, PCWSTR::null(), None) }?;
            perform(&operation)
        })
    });
    done.map(|()| sample)
}

fn recycle(item_at: &Path) -> Result<(), String> {
    in_apartment(|| {
        let operation = operation(FOFX_RECYCLEONDELETE)?;
        // SAFETY: a live shell item, and no sink.
        unsafe { operation.DeleteItem(&item(item_at)?, None) }?;
        perform(&operation)
    })
}

/// Erases what the Recycle Bin of the suite's `volume` holds, and says how
/// many items that was, their records aside.
fn empty(volume: &Path) -> Result<usize, String> {
    let bin = volume.join("$Recycle.Bin");
    if !bin.exists() {
        return Ok(0);
    }
    let mut items = 0;
    for user in std::fs::read_dir(&bin).map_err(io(&bin))? {
        let user = user.map_err(io(&bin))?.path();
        for held in std::fs::read_dir(&user).map_err(io(&user))? {
            let held = held.map_err(io(&user))?;
            let name = held.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("$R") {
                items += 1;
            } else if !name.starts_with("$I") {
                continue;
            }
            let path = held.path();
            if path.is_dir() {
                delete_fixture(&path)?;
            } else {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "a fixture the suite recycled on its own disk image, or its record"
                )]
                std::fs::remove_file(&path).map_err(io(&path))?;
            }
        }
    }
    Ok(items)
}

/// Recycles `folder` and then erases it from its volume's Recycle Bin. It's
/// an error for the folder to go anywhere else.
fn explorer_recycle(folder: &Path) -> Result<(Sample, String), String> {
    let volume = folder.parent().unwrap_or(folder);
    empty(volume)?;
    let (sample, done) = measure::here(|| recycle(folder));
    done?;
    match empty(volume)? {
        1 if !folder.exists() => Ok((sample, "1 moved to the Recycle Bin".into())),
        items => Err(format!(
            "{}: the shell left {items} items in its volume's Recycle Bin, not 1",
            folder.display()
        )),
    }
}

/// The folder's items as Explorer's view asks the shell for them, counted
/// and no more: no names, sizes or dates read, and nothing sorted.
fn explorer_list(dir: &Path) -> Result<(Sample, usize), String> {
    let (sample, found) = measure::here(|| {
        in_apartment(|| {
            // SAFETY: a live shell item, no bind context, and the handler
            // that enumerates its children.
            let items: IEnumShellItems =
                unsafe { item(dir)?.BindToHandler(None, &BHID_EnumItems) }?;
            let mut found = 0;
            loop {
                let mut batch: [Option<IShellItem>; 64] = [const { None }; 64];
                let mut got = 0;
                // SAFETY: room for 64 items, and where to say how many came.
                unsafe { items.Next(&mut batch, Some(&mut got)) }?;
                if got == 0 {
                    return Ok(found);
                }
                found += got as usize;
            }
        })
    });
    found.map(|found| (sample, found))
}

/// `robocopy`, quietly, giving up on a file it can't copy rather than
/// waiting to try again. Its exit code is a set of flags, where 8 and up
/// say something failed and less says what was copied.
fn robocopy(tree: &Path, into: &Path, more: &[&str]) -> Result<Sample, String> {
    let to = into.join(tree.file_name().unwrap_or_default());
    let mut command = Command::new("robocopy");
    command
        .arg(tree)
        .arg(to)
        .args(["/E", "/SL", "/R:0", "/W:0"])
        .args(["/NFL", "/NDL", "/NJH", "/NJS", "/NP"])
        .args(more);
    let (sample, ran) = measure::child(&mut command)?;
    if ran.code.is_some_and(|code| code < 8) {
        Ok(sample)
    } else {
        Err(format!("{command:?} failed with {:?}", ran.code))
    }
}

pub(super) const COPIES: &[(&str, Copy)] = &[
    ("Explorer's IFileOperation", explorer_copy),
    ("robocopy /E /SL", |tree, into| robocopy(tree, into, &[])),
    ("robocopy /E /SL /MT:8", |tree, into| {
        robocopy(tree, into, &["/MT:8"])
    }),
    ("xcopy /E /B", |tree, into| {
        let to = into.join(tree.file_name().unwrap_or_default());
        let (sample, _) = process(
            Command::new("xcopy")
                .arg(tree)
                .arg(to)
                .args(["/E", "/B", "/I", "/H", "/K", "/Q", "/Y"]),
        )?;
        Ok(sample)
    }),
];

pub(super) const LISTS: &[(&str, List)] = &[
    ("Explorer's shell items, unsorted", explorer_list),
    ("dir /b", |dir| {
        let (sample, printed) = process(
            Command::new("cmd")
                .args(["/d", "/c", "dir", "/b"])
                .current_dir(dir),
        )?;
        Ok((sample, lines(&printed)))
    }),
    ("PowerShell Get-ChildItem -Name", |dir| {
        let (sample, printed) = process(
            Command::new("powershell")
                .args(["-NoProfile", "-Command", "Get-ChildItem -Name"])
                .current_dir(dir),
        )?;
        Ok((sample, lines(&printed)))
    }),
];

pub(super) const REMOVALS: &[(&str, Remove)] = &[
    (
        "Explorer's IFileOperation, to the Recycle Bin",
        explorer_recycle,
    ),
    ("rd /s /q", |folder| {
        let (sample, _) = process(
            Command::new("cmd")
                .args(["/d", "/c", "rd", "/s", "/q"])
                .arg(folder),
        )?;
        Ok((sample, format!("{} left", u8::from(folder.exists()))))
    }),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suites::walk_count;
    use std::path::PathBuf;

    fn tree(dir: &Path) -> (PathBuf, PathBuf) {
        let (tree, into) = (dir.join("tree"), dir.join("into"));
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir(&into).unwrap();
        std::fs::write(tree.join("a.txt"), "a").unwrap();
        std::fs::write(tree.join("sub/b.txt"), "b").unwrap();
        (tree, into)
    }

    #[test]
    fn explorer_copies_a_folder_and_counts_a_folder_s_items() {
        let dir = tempfile::tempdir().unwrap();
        let (tree, into) = tree(dir.path());
        explorer_copy(&tree, &into).unwrap();
        assert_eq!(walk_count(&into.join("tree")).unwrap(), 3);
        assert_eq!(explorer_list(&tree).unwrap().1, 2);
    }
}
