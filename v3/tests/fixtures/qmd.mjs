import fs from "node:fs";
import path from "node:path";
import {createHash} from "node:crypto";
export async function createStore({dbPath,config}){
 const dir=config.collections.completed.path;
 const paths=fs.readdirSync(dir);
 const url=process.env.QMD_MODEL_ENDPOINT+"/embeddings";
 const token=process.env.QMD_API_KEY;
 const send=key=>fetch(url,{method:"POST",headers:{authorization:"Bearer "+key},body:"{}"});
 async function probe(){
   if((await send("bad")).status!==403 || (await send(token)).status!==200) throw Error();
 }
 return {
   async update(){fs.writeFileSync(dbPath,"fake");return {skipped:0}},
   async embed(){await probe();return {errors:0}},
   internal:{db:{prepare(sql){return {all:()=>sql.includes("quick_check")?[{quick_check:"ok"}]:paths.map(path=>({path})),get:()=>undefined}}}},
   async searchVector(q){
     await probe();
     if(q==="hang"){
       fs.writeFileSync("active.tmp",JSON.stringify([new URL(url).port,token]));
       fs.renameSync("active.tmp","active");
       await new Promise(r=>setTimeout(r,10000));
     }
     return paths.map(p=>({filepath:"qmd://completed/"+p,hash:createHash("sha256").update(fs.readFileSync(path.join(dir,p))).digest("hex"),chunkPos:0,snippet:"secret"}));
   },async close(){}
 }
}
