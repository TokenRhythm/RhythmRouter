import { useEffect, useState } from 'react';
import { Check, Copy, Download, FolderOpen, ShieldAlert, X } from 'lucide-react';
import { L } from '../i18n';
import type { PreparedFile } from '../types';

export interface PendingManualSave {
  action: 'bind' | 'unbind';
  agentId: string;
  agentName: string;
  stashJson?: string;
  files: PreparedFile[];
}

interface Props {
  pending: PendingManualSave | null;
  onClose: () => void;
  onCompleted: (pending: PendingManualSave) => Promise<void>;
  onToast: (msg: string) => void;
}

interface FsWritable {
  write: (data: string) => Promise<void>;
  close: () => Promise<void>;
}

interface FsFileHandle {
  createWritable: () => Promise<FsWritable>;
}

interface FsDirHandle {
  name: string;
  getFileHandle: (name: string, opts?: { create?: boolean }) => Promise<FsFileHandle>;
  queryPermission?: (opts: { mode: 'readwrite' }) => Promise<string>;
  requestPermission?: (opts: { mode: 'readwrite' }) => Promise<string>;
}

interface PickerWindow {
  showDirectoryPicker?: (opts?: { mode?: 'read' | 'readwrite' }) => Promise<FsDirHandle>;
}

function parentDirOf(fullPath: string): string {
  const norm = fullPath.replace(/\//g, '\\');
  const idx = norm.lastIndexOf('\\');
  return idx > 0 ? norm.slice(0, idx) : fullPath;
}

// Persist authorized directory handles in IndexedDB so subsequent bind/unbind needs 0 dialogs!
function openHandleDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open('rhythm-fs-handles', 1);
    req.onupgradeneeded = () => {
      req.result.createObjectStore('dirs');
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function loadCachedDirHandle(dirPath: string): Promise<FsDirHandle | null> {
  try {
    const db = await openHandleDb();
    return await new Promise((resolve) => {
      const tx = db.transaction('dirs', 'readonly');
      const req = tx.objectStore('dirs').get(dirPath.toLowerCase());
      req.onsuccess = () => resolve((req.result as FsDirHandle) || null);
      req.onerror = () => resolve(null);
    });
  } catch {
    return null;
  }
}

async function saveCachedDirHandle(dirPath: string, handle: FsDirHandle): Promise<void> {
  try {
    const db = await openHandleDb();
    await new Promise<void>((resolve) => {
      const tx = db.transaction('dirs', 'readwrite');
      tx.objectStore('dirs').put(handle, dirPath.toLowerCase());
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    });
  } catch {
    // ignore IndexedDB errors
  }
}

export function SaveFallbackModal({ pending, onClose, onCompleted, onToast }: Props) {
  const [savedMap, setSavedMap] = useState<Record<string, boolean>>({});
  const [busyPath, setBusyPath] = useState<string | null>(null);
  const [cachedDirs, setCachedDirs] = useState<Record<string, FsDirHandle>>({});

  useEffect(() => {
    if (!pending) return;
    setSavedMap({});
    (async () => {
      const map: Record<string, FsDirHandle> = {};
      for (const f of pending.files) {
        const dir = parentDirOf(f.path);
        const h = await loadCachedDirHandle(dir);
        if (h) map[dir] = h;
      }
      setCachedDirs(map);
    })();
  }, [pending]);

  if (!pending) return null;

  const supportsDirPicker = Boolean((window as unknown as PickerWindow).showDirectoryPicker);

  /**
   * Uses `showDirectoryPicker` + `dirHandle.getFileHandle(name, { create: true })`
   * instead of `showSaveFilePicker`!
   * Why: `showSaveFilePicker` truncates the existing file to 0 bytes inside Windows shell32
   * BEFORE returning to Chrome, racing with running agents' `fs.watch` (`InvalidStateError`).
   * `showDirectoryPicker` never truncates prematurely—Chrome writes to `.crswap` and atomically
   * renames over the target file even while WorkBuddy / Claude Code is actively running!
   */
  const handleAtomicDirWrite = async (file: PreparedFile, forcePickNew = false) => {
    const dirPath = parentDirOf(file.path);
    const expectedFolder = dirPath.split('\\').pop() || '';

    try {
      await navigator.clipboard.writeText(dirPath);
    } catch {
      // ignore
    }

    const win = window as unknown as PickerWindow;
    if (!win.showDirectoryPicker) {
      downloadFile(file);
      return;
    }

    setBusyPath(file.path);
    try {
      let dirHandle = !forcePickNew ? cachedDirs[dirPath] || null : null;
      if (dirHandle) {
        const perm = dirHandle.requestPermission
          ? await dirHandle.requestPermission({ mode: 'readwrite' })
          : 'granted';
        if (perm !== 'granted') {
          dirHandle = null;
        }
      }

      if (!dirHandle) {
        dirHandle = await win.showDirectoryPicker({ mode: 'readwrite' });
        if (
          expectedFolder &&
          dirHandle.name.toLowerCase() !== expectedFolder.toLowerCase()
        ) {
          onToast(
            L(
              `选中的目录是「${dirHandle.name}」，请选择目标目录「${dirPath}」（已复制到剪贴板，可在地址栏粘贴回车）`,
              `You picked "${dirHandle.name}" — please choose the target folder "${dirPath}" (path copied to clipboard; paste it in the address bar and press Enter)`,
            ),
          );
          setBusyPath(null);
          return;
        }
        await saveCachedDirHandle(dirPath, dirHandle);
        setCachedDirs((prev) => ({ ...prev, [dirPath]: dirHandle! }));
      }

      // Write all pending files that live in this same directory in one shot!
      const nextSaved = { ...savedMap };
      for (const target of pending.files) {
        if (parentDirOf(target.path).toLowerCase() === dirPath.toLowerCase()) {
          const fh = await dirHandle.getFileHandle(target.filename, { create: true });
          const writable = await fh.createWritable();
          await writable.write(target.content);
          await writable.close();
          nextSaved[target.path] = true;
        }
      }
      setSavedMap(nextSaved);

      if (pending.files.every((f) => nextSaved[f.path])) {
        setSavedMap({});
        await onCompleted(pending);
      } else {
        onToast(
          L(
            `已原子写入 ${file.filename}，请继续授权下一个目录`,
            `${file.filename} written atomically — authorize the next folder to continue`,
          ),
        );
      }
    } catch (e) {
      const err = e as Error;
      if (err.name !== 'AbortError') {
        onToast(L(`写入失败：${err.message}`, `Write failed: ${err.message}`));
      }
    } finally {
      setBusyPath(null);
    }
  };

  const downloadFile = (file: PreparedFile) => {
    const blob = new Blob([file.content], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = file.filename;
    a.click();
    URL.revokeObjectURL(url);
    onToast(
      L(
        `已下载 ${file.filename}，覆盖至目标路径后点击下方「我已完成覆盖」`,
        `Downloaded ${file.filename} — copy it over the target path, then click "I've copied it manually" below`,
      ),
    );
  };

  return (
    <div
      onClick={onClose}
      className="fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-lg rounded-xl border border-[var(--border)] bg-[var(--card)] shadow-2xl overflow-hidden text-xs"
      >
        <div className="px-4 py-3 border-b border-[var(--card-border)] flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 font-semibold text-[13px]">
            <ShieldAlert className="w-4 h-4 text-[var(--warning)] shrink-0" />
            <span>
              {L('目录级原子写入', 'Atomic folder-level write:')} {pending.agentName}（
              {pending.action === 'bind'
                ? L('无需关闭客户端 · 无损合并', 'no need to close the client · lossless merge')
                : L('还原原始配置', 'restore original config')}）
            </span>
          </div>
          <button
            onClick={() => {
              setSavedMap({});
              onClose();
            }}
            className="w-6 h-6 rounded flex items-center justify-center text-[var(--muted-foreground)] hover:text-[var(--foreground)] cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-4 space-y-3">
          <div className="text-[var(--muted-foreground)] leading-relaxed">
            {L('点击下方 ', 'Click ')}
            <strong>{L('「授权目录原子写入」', '"Authorize folder write"')}</strong>
            {L(
              ' 会自动复制目录路径并打开系统选目录窗口：在顶部地址栏粘贴 ',
              ' below to copy the folder path and open the system folder picker: paste ',
            )}
            <code className="px-1 py-0.5 rounded surface-subtle text-[var(--foreground)]">
              Ctrl + V
            </code>{' '}
            {L(
              '回车并点「选择文件夹」，即会通过临时文件原子替换（',
              ' into the address bar, press Enter and pick the folder. The file is swapped in atomically via a temp file (',
            )}
            <strong>
              {L(`${pending.agentName} 运行中也可直接操作`, `safe while ${pending.agentName} is running`)}
            </strong>
            {L(
              '，同目录多文件一次写完，首次授权后自动记住该目录）。',
              '; all files in the same folder are written at once, and the folder is remembered after the first authorization).',
            )}
          </div>

          <div className="space-y-2">
            {(() => {
              const groups = new Map<string, { dir: string; files: PreparedFile[] }>();
              for (const f of pending.files) {
                const dir = parentDirOf(f.path);
                const key = dir.toLowerCase();
                const g = groups.get(key);
                if (g) g.files.push(f);
                else groups.set(key, { dir, files: [f] });
              }
              return Array.from(groups.values()).map((g) => {
                const done = g.files.every((f) => Boolean(savedMap[f.path]));
                const hasCached = Boolean(cachedDirs[g.dir]);
                const anchor = g.files[0];
                const isBusy = g.files.some((f) => busyPath === f.path);
                return (
                  <div
                    key={g.dir}
                    className="rounded-lg border border-[var(--border)] surface-subtle p-3 space-y-2"
                  >
                    <div className="flex items-center justify-between gap-2 flex-wrap">
                      <div className="flex items-center gap-1.5 flex-wrap min-w-0">
                        {g.files.map((f) => (
                          <span
                            key={f.path}
                            className="font-semibold font-mono px-1.5 py-0.5 rounded bg-[var(--card)] border border-[var(--card-border)]"
                          >
                            {f.filename}
                          </span>
                        ))}
                      </div>
                      <div className="flex items-center gap-1.5 shrink-0">
                        {hasCached && !done && (
                          <span className="chip-pinned px-2 py-0.5 rounded-full">{L('已记住目录', 'Folder remembered')}</span>
                        )}
                        {done && (
                          <span className="chip-success px-2 py-0.5 rounded-full inline-flex items-center gap-1">
                            <Check className="w-3 h-3" />
                            {L('已写入', 'Written')}
                          </span>
                        )}
                      </div>
                    </div>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <code className="text-[var(--muted-foreground)] break-all flex-1 min-w-[180px]">
                        {g.dir}
                      </code>
                      <div className="flex items-center gap-1.5 shrink-0">
                        {g.files.length === 1 && (
                          <button
                            onClick={async () => {
                              await navigator.clipboard?.writeText(anchor.content);
                              onToast(L(`已复制 ${anchor.filename} 完整内容`, `Copied full contents of ${anchor.filename}`));
                            }}
                            title={L('复制完整文件内容', 'Copy full file contents')}
                            className="h-7 px-2 rounded border border-[var(--border)] bg-[var(--card)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                          >
                            <Copy className="w-3 h-3" />
                            <span>{L('内容', 'Copy')}</span>
                          </button>
                        )}
                        {supportsDirPicker ? (
                          <button
                            onClick={() => handleAtomicDirWrite(anchor, false)}
                            disabled={isBusy}
                            className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium inline-flex items-center gap-1.5 hover:opacity-90 cursor-pointer"
                          >
                            <FolderOpen className="w-3.5 h-3.5" />
                            <span>
                              {hasCached
                                ? L(
                                    `直接原子写入${g.files.length > 1 ? ` (${g.files.length} 个文件)` : ''}`,
                                    `Write atomically${g.files.length > 1 ? ` (${g.files.length} files)` : ''}`,
                                  )
                                : L(
                                    `授权目录原子写入${g.files.length > 1 ? ` (${g.files.length} 个文件)` : ''}`,
                                    `Authorize folder write${g.files.length > 1 ? ` (${g.files.length} files)` : ''}`,
                                  )}
                            </span>
                          </button>
                        ) : (
                          <button
                            onClick={() => g.files.forEach((f) => downloadFile(f))}
                            className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium inline-flex items-center gap-1.5 hover:opacity-90 cursor-pointer"
                          >
                            <Download className="w-3.5 h-3.5" />
                            <span>{L('下载文件', 'Download file')}</span>
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                );
              });
            })()}
          </div>
        </div>

        <div className="px-4 py-2.5 border-t border-[var(--card-border)] surface-subtle flex items-center justify-between gap-2">
          <span className="text-[var(--muted-foreground)]">
            {L('写入后自动校验磁盘文件并保存无损还原快照', 'Verifies the file on disk and saves a lossless restore snapshot')}
          </span>
          <button
            onClick={() => onCompleted(pending)}
            className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] font-medium cursor-pointer shrink-0"
          >
            {L('我已手动覆盖', "I've copied it manually")}
          </button>
        </div>
      </div>
    </div>
  );
}
