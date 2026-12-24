// M11-T30: runs one network operation to its end outside the remote bar (e.g. fetching a pull
// request head), letting Git's questions through while it runs.
import { gitRemoteStart, gitRemoteStatus, type GitRemoteAction, type GitRemoteFinished, type GitRepoTarget } from "./api";
import { beginGitNetwork } from "./gitPrompt";

export async function runRemote(target: GitRepoTarget, repoKey: string, action: GitRemoteAction, pollMs = 500): Promise<GitRemoteFinished> {
  const { op_id } = await gitRemoteStart(target, action);
  const end = beginGitNetwork(repoKey);
  try {
    for (;;) {
      await new Promise(resolve => setTimeout(resolve, pollMs));
      const status = await gitRemoteStatus(target).catch(() => null);
      if (!status || status.running?.op_id === op_id) continue;
      if (status.finished?.op_id === op_id) return status.finished;
    }
  } finally { end(); }
}
