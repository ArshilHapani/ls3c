export interface UploadEntry {
  file: File;
  relPath: string;
}

interface FileSystemEntryLike {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (success: (f: File) => void, error?: (e: unknown) => void) => void;
  createReader?: () => {
    readEntries: (
      success: (entries: FileSystemEntryLike[]) => void,
      error?: (e: unknown) => void
    ) => void;
  };
}

async function readEntryFiles(
  entry: FileSystemEntryLike,
  basePath = ""
): Promise<UploadEntry[]> {
  if (entry.isFile && entry.file) {
    const file = await new Promise<File>((resolve, reject) =>
      entry.file!(resolve, reject)
    );
    return [{ file, relPath: basePath + file.name }];
  }
  if (entry.isDirectory && entry.createReader) {
    const reader = entry.createReader();
    const allEntries: FileSystemEntryLike[] = [];
    while (true) {
      const batch = await new Promise<FileSystemEntryLike[]>((resolve, reject) =>
        reader.readEntries(resolve, reject)
      );
      if (!batch.length) break;
      allEntries.push(...batch);
    }
    const nested: UploadEntry[] = [];
    for (const child of allEntries) {
      const items = await readEntryFiles(child, `${basePath}${entry.name}/`);
      nested.push(...items);
    }
    return nested;
  }
  return [];
}

export async function collectDroppedEntries(
  dataTransfer: DataTransfer | null
): Promise<UploadEntry[]> {
  const items = Array.from(dataTransfer?.items || []);
  const files = Array.from(dataTransfer?.files || []);
  if (items.length && typeof items[0].webkitGetAsEntry === "function") {
    // Read all DataTransferItem entries synchronously before any await,
    // because browsers clear DataTransfer after the drop handler yields.
    const rawEntries = items
      .map((item) => item.webkitGetAsEntry() as unknown as FileSystemEntryLike | null)
      .filter((e): e is FileSystemEntryLike => e !== null);
    const out: UploadEntry[] = [];
    for (const entry of rawEntries) {
      out.push(...(await readEntryFiles(entry)));
    }
    if (out.length) return out;
  }
  return files.map((file) => ({
    file,
    relPath: file.name,
  }));
}
