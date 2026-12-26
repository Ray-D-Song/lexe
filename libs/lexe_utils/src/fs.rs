// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{fs::FileType, io, path::PathBuf};

#[cfg(feature = "fs")]
use tokio::fs as tokio_fs;

pub struct DirectoryWalker<T>
where
    T: Fn(&str) -> bool,
{
    stack: Vec<(PathBuf, Option<FileType>)>,
    filter: T,
    recursive: bool,
    eat_root: bool,
}

impl<T> DirectoryWalker<T>
where
    T: Fn(&str) -> bool,
{
    pub fn new(root: PathBuf, filter: T) -> Self {
        Self {
            stack: vec![(root, None)],
            filter,
            recursive: false,
            eat_root: true,
        }
    }

    pub fn set_recursive(&mut self, recursive: bool) {
        self.recursive = recursive;
    }

    pub async fn walk(&mut self) -> io::Result<Option<(PathBuf, FileType)>> {
        #[cfg(not(feature = "fs"))]
        {
            return self.walk_sync();
        }
        #[cfg(feature = "fs")]
        {
            if self.eat_root {
                self.eat_root = false;
                let (dir, _) = self.stack.pop().unwrap();
                self.append_stack(&dir).await?;
            }
            if let Some((entry, file_type)) = self.stack.pop() {
                let file_type = file_type.unwrap();
                if self.recursive && file_type.is_dir() {
                    self.append_stack(&entry).await?;
                }

                Ok(Some((entry, file_type)))
            } else {
                Ok(None)
            }
        }
    }

    pub fn walk_sync(&mut self) -> io::Result<Option<(PathBuf, FileType)>> {
        if self.eat_root {
            self.eat_root = false;
            let (dir, _) = self.stack.pop().unwrap();
            self.append_stack_sync(&dir)?;
        }
        if let Some((entry, file_type)) = self.stack.pop() {
            let file_type = file_type.unwrap();
            if self.recursive && file_type.is_dir() {
                self.append_stack_sync(&entry)?;
            }

            Ok(Some((entry, file_type)))
        } else {
            Ok(None)
        }
    }

    #[cfg(feature = "fs")]
    async fn append_stack(&mut self, dir: &PathBuf) -> io::Result<()> {
        let mut stream = tokio_fs::read_dir(dir).await?;

        while let Some(entry) = stream.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(self.filter)(name.as_ref()) {
                continue;
            }
            // Use the directory record. A second path lookup after enumeration
            // can lose a renamed file or report its replacement's type.
            self.stack
                .push((entry.path(), Some(entry.file_type().await?)));
        }
        Ok(())
    }

    fn append_stack_sync(&mut self, dir: &PathBuf) -> io::Result<()> {
        let dir = std::fs::read_dir(dir)?;

        for entry in dir {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(self.filter)(name.as_ref()) {
                continue;
            }
            self.stack.push((entry.path(), Some(entry.file_type()?)))
        }

        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn directory_entry_type_survives_a_rename_during_enumeration() {
        let root = std::env::temp_dir().join(format!("lexe-walk-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join("before");
        let moved = root.join("after");
        for sync in [true, false] {
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("file"), b"").unwrap();
            let mut walker = DirectoryWalker::new(dir.clone(), |_| {
                // This hook runs after reading the entry and before returning its type.
                fs::rename(&dir, &moved).unwrap();
                true
            });
            let result = if sync {
                walker.walk_sync()
            } else {
                walker.walk().await
            };
            fs::remove_dir_all(&moved).unwrap();
            let (entry, kind) = result.unwrap().unwrap();
            assert_eq!(entry, dir.join("file"));
            assert!(kind.is_file());
        }
        fs::remove_dir(root).unwrap();
    }
}
