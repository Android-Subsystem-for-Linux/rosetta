use super::*;
use crate::runtime::files::Update;

impl Fixture {
    pub(super) fn import_file(&self) {
        let copy = rustix::io::fcntl_dupfd_cloexec(&self.extra.fd, 0).unwrap();
        self.import_files(0, 1, vec![(2, 11, 0, copy)]);
    }

    pub fn import_files(
        &self,
        base_revision: u64,
        revision: u64,
        entries: Vec<(u64, u64, i32, OwnedFd)>,
    ) {
        let mut descriptors = Vec::with_capacity(entries.len());
        let mut upsert = Vec::with_capacity(entries.len());
        let mut files = Vec::with_capacity(entries.len());
        for (index, (descriptor_id, file_id, flags, fd)) in entries.into_iter().enumerate() {
            descriptors.push((descriptor_id, index as u32, flags));
            upsert.push((file_id, descriptor_id));
            files.push(fd);
        }
        let applied = self
            .executor
            .files_updated(Update {
                base_revision,
                revision,
                descriptors,
                upsert,
                removed: Vec::new(),
                retired: Vec::new(),
                files,
            })
            .unwrap();
        assert_eq!(applied, revision);
    }
}
