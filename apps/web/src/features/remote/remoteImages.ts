export type ImageRef = { id: string; name: string; size: number; mime: string };
type StoredImage = ImageRef & { key: string; scope: string; session: string; dataUrl: string; at: number };
export const MAX_IMAGE_BYTES = 2 * 1024 * 1024;
export const MAX_TOTAL_IMAGE_BYTES = 4 * 1024 * 1024;
const formats = new Set(["image/png", "image/jpeg", "image/webp"]);
export function validImageRef(value: unknown): value is ImageRef {
  if (!value || typeof value !== "object") return false;
  const image = value as ImageRef;
  return typeof image.id === "string" && /^[0-9a-f-]{36}$/i.test(image.id) && typeof image.name === "string" && image.name.length <= 200
    && Number.isSafeInteger(image.size) && image.size > 0 && image.size <= MAX_IMAGE_BYTES && formats.has(image.mime);
}
function result<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve,reject) => { request.onsuccess=()=>resolve(request.result);request.onerror=()=>reject(request.error); });
}
async function database(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("vibe-remote-images-v1", 1);
    let expired = false;
    const timer = setTimeout(() => { expired = true; reject(new Error("Image storage unavailable")); }, 5000);
    request.onupgradeneeded = () => {
      const store = request.result.createObjectStore("images", { keyPath: "key" });
      store.createIndex("scope", "scope");
    };
    request.onsuccess = () => {
      clearTimeout(timer);
      if (expired) request.result.close(); else resolve(request.result);
    };
    request.onerror = () => { clearTimeout(timer); reject(request.error); };
    request.onblocked = () => { clearTimeout(timer); expired = true; reject(new Error("Image storage blocked")); };
  });
}
export class RemoteImageStore {
  private key(scope:string,session:string,id:string) { return JSON.stringify([scope,session,id]); }
  private async access<T>(write:boolean, work:(store:IDBObjectStore)=>Promise<T>):Promise<T> {
    const db=await database();
    try {
      const transaction=db.transaction("images",write?"readwrite":"readonly");
      const done=new Promise<void>((resolve,reject)=>{transaction.oncomplete=()=>resolve();transaction.onabort=transaction.onerror=()=>reject(transaction.error);});
      void done.catch(()=>undefined);
      const value=await work(transaction.objectStore("images"));await done;return value;
    } finally { db.close(); }
  }
  async put(scope:string,session:string,image:ImageRef,dataUrl:string):Promise<void> {
    await this.access(true,async store=>{
      const rows=await result(store.index("scope").getAll(scope)) as StoredImage[];
      const live=rows.filter(row=>Date.now()-row.at<7*86400_000);
      for(const row of rows) if(!live.includes(row)) store.delete(row.key);
      if(live.reduce((bytes,row)=>bytes+row.size,0)+image.size>32*1024*1024) throw new Error("Image storage limit");
      await result(store.put({...image,key:this.key(scope,session,image.id),scope,session,dataUrl,at:Date.now()}));
    });
  }
  async get(scope:string,session:string,id:string):Promise<string|undefined> {
    return this.access(false,async store=>{
      const value=await result(store.get(this.key(scope,session,id))) as StoredImage|undefined;
      return value && validImageRef(value) && value.scope===scope && value.session===session && Date.now()-value.at<7*86400_000
        && typeof value.dataUrl === "string" && value.dataUrl.length <= 2_800_000 && value.dataUrl.startsWith(`data:${value.mime};base64,`) ? value.dataUrl : undefined;
    });
  }
  async remove(scope:string,session:string,id:string):Promise<void> { await this.access(true,async store=>{await result(store.delete(this.key(scope,session,id)));}); }
  async clear(scope:string):Promise<void> { await this.access(true,async store=>{for(const key of await result(store.index("scope").getAllKeys(scope))) store.delete(key);}); }
}

/** Keep small originals sharp; resize large phone photos before storing or sending. */
export async function prepareImage(file:File,id:string):Promise<{ref:ImageRef;dataUrl:string}> {
  if(!formats.has(file.type) || !file.size || file.size>20*1024*1024) throw new Error("Invalid image");
  const bitmap=await createImageBitmap(file);
  let content:Blob=file;
  try {
    if(file.size>MAX_IMAGE_BYTES || Math.max(bitmap.width,bitmap.height)>4096) {
      const scale=Math.min(1,2048/Math.max(bitmap.width,bitmap.height));
      const canvas=document.createElement("canvas");canvas.width=Math.max(1,Math.round(bitmap.width*scale));canvas.height=Math.max(1,Math.round(bitmap.height*scale));
      const context=canvas.getContext("2d");if(!context) throw new Error("Image conversion unavailable");
      context.fillStyle="#fff";context.fillRect(0,0,canvas.width,canvas.height);context.drawImage(bitmap,0,0,canvas.width,canvas.height);
      content=await new Promise<Blob>((resolve,reject)=>canvas.toBlob(blob=>blob?resolve(blob):reject(new Error("Image conversion failed")),"image/jpeg",0.82));
    }
  } finally { bitmap.close(); }
  if(content.size>MAX_IMAGE_BYTES) throw new Error("Image too large");
  const dataUrl=await new Promise<string>((resolve,reject)=>{const reader=new FileReader();reader.onload=()=>resolve(String(reader.result));reader.onerror=()=>reject(reader.error);reader.readAsDataURL(content);});
  const name=content.type!==file.type?file.name.replace(/\.[^.]+$/,"")+".jpg":file.name;
  return {ref:{id,name:name.slice(0,200),size:content.size,mime:content.type},dataUrl};
}
