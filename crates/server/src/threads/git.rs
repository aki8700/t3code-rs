use crate::coordinator::RunCoordinator;
use t3_core::{CoreError, CoreResult, Store};
use t3_git::GitManager;
use uuid::Uuid;

impl RunCoordinator {
    pub async fn git_stage(&self, thread_id: Uuid, rel_path: &str) -> CoreResult<()> {
        let thread = self.0.store.get_thread(thread_id).await?;
        let workspace = self.workspace(&thread).await?;
        GitManager::stage_file(&workspace, rel_path).await
    }

    pub async fn git_discard(&self, thread_id: Uuid, rel_path: &str) -> CoreResult<()> {
        let _thread = self.lock_thread(thread_id).await;
        if self.active().contains_key(&thread_id) {
            return Err(CoreError::InvalidArgument(
                "cannot discard files while thread has an active run".into(),
            ));
        }
        let thread = self.0.store.get_thread(thread_id).await?;
        let workspace = self.workspace(&thread).await?;
        GitManager::discard_file(&workspace, rel_path).await
    }

    pub async fn git_commit(&self, thread_id: Uuid, message: &str) -> CoreResult<String> {
        let _thread = self.lock_thread(thread_id).await;
        if self.active().contains_key(&thread_id) {
            return Err(CoreError::InvalidArgument(
                "cannot commit while thread has an active run".into(),
            ));
        }
        let thread = self.0.store.get_thread(thread_id).await?;
        let workspace = self.workspace(&thread).await?;
        GitManager::commit(&workspace, message).await
    }
}
