$ErrorActionPreference = 'Stop'
# Only the platform adapter supplies these variables. No window focus or global input is used.
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
public static class VkConsoleInterrupt {
 [DllImport("kernel32.dll",SetLastError=true)] static extern bool FreeConsole();
 [DllImport("kernel32.dll",SetLastError=true)] static extern bool AttachConsole(uint id);
 [DllImport("kernel32.dll",SetLastError=true)] static extern uint GetConsoleProcessList([Out] uint[] ids,uint size);
 [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
 [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern IntPtr CreateFile(string name,uint access,uint share,IntPtr sec,uint creation,uint flags,IntPtr template);
 [DllImport("kernel32.dll",SetLastError=true)] static extern bool GetConsoleMode(IntPtr h,out uint mode);
 [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
 [DllImport("kernel32.dll",SetLastError=true)] static extern IntPtr CreateToolhelp32Snapshot(uint flags,uint pid);
 [StructLayout(LayoutKind.Sequential,CharSet=CharSet.Unicode)] struct ProcessEntry {
  public uint size,usage,id;public IntPtr heap;public uint module,threads,parent;public int priority;public uint flags;
  [MarshalAs(UnmanagedType.ByValTStr,SizeConst=260)] public string name;
 }
 [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool Process32First(IntPtr h,ref ProcessEntry e);
 [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool Process32Next(IntPtr h,ref ProcessEntry e);
 [StructLayout(LayoutKind.Explicit,Size=20)] struct InputRecord {
  [FieldOffset(0)] public ushort type;[FieldOffset(4)] public int down;[FieldOffset(8)] public ushort repeat;
  [FieldOffset(10)] public ushort key;[FieldOffset(12)] public ushort scan;[FieldOffset(14)] public char character;[FieldOffset(16)] public uint control;
 }
 [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool WriteConsoleInput(IntPtr h,InputRecord[] inputs,uint length,out uint written);
 static long Start(uint pid) {using(var p=Process.GetProcessById((int)pid)){return p.StartTime.ToUniversalTime().ToFileTimeUtc();}}
 static Dictionary<uint,uint> Parents() {
  var h=CreateToolhelp32Snapshot(2,0);if(h==new IntPtr(-1))throw new Exception("unavailable");
  try {var e=new ProcessEntry();e.size=(uint)Marshal.SizeOf(e);var d=new Dictionary<uint,uint>();
   if(!Process32First(h,ref e))throw new Exception("unavailable");
   do {if(d.Count>=65536||d.ContainsKey(e.id))throw new Exception("unavailable");d.Add(e.id,e.parent);}while(Process32Next(h,ref e));
   if(Marshal.GetLastWin32Error()!=18)throw new Exception("unavailable");return d;
  } finally {CloseHandle(h);}
 }
 static string Snapshot(uint pid,long start,IntPtr input) {
  if(Start(pid)!=start)throw new Exception("identity_mismatch");
  var ids=new uint[64];uint count=GetConsoleProcessList(ids,64);uint own=(uint)Process.GetCurrentProcess().Id;
  if(count==0||count>64||!ids.Take((int)count).Contains(pid))throw new Exception("unavailable");
  var members=ids.Take((int)count).Where(x=>x!=own).OrderBy(x=>x).ToArray();
  if(members.Distinct().Count()!=members.Length)throw new Exception("unavailable");
  var parents=Parents();var chain=new HashSet<uint>();uint current=pid;long currentStart=start;
  for(int i=0;i<64;i++) {
   if(!chain.Add(current))throw new Exception("identity_mismatch");
   uint parent;if(!parents.TryGetValue(current,out parent)||parent==0)break;
   if(members.Contains(parent)) {long ps=Start(parent);if(ps>currentStart)throw new Exception("identity_mismatch");currentStart=ps;}
   else break;
   current=parent;
  }
  if(members.Any(x=>!chain.Contains(x)))throw new Exception("ambiguous_console");
  var ownSession=Process.GetCurrentProcess().SessionId;
  foreach(var id in members)using(var p=Process.GetProcessById((int)id))if(p.SessionId!=ownSession)throw new Exception("identity_mismatch");
  uint mode;if(!GetConsoleMode(input,out mode)||(mode&7)!=0||(mode&512)==0)throw new Exception("raw_input_required");
  long window=GetConsoleWindow().ToInt64();if(window==0)throw new Exception("unavailable");
  var token=window+":"+mode+":"+String.Join(",",members.Select(x=>x+"-"+Start(x)));
  if(Start(pid)!=start)throw new Exception("identity_mismatch");return token;
 }
 // Overlapping phone/list/stop requests must not mistake another short-lived verifier
 // for an unrelated console reader. Serialize attachment across Service/helper processes.
 public static string Run(uint pid,long start,string action,string expected) {
  using(var gate=new System.Threading.Mutex(false,@"Local\VibeKeeper-ConsoleInterrupt-"+pid+"-"+start)) {
   bool held=false;
   try {
    try {held=gate.WaitOne(2000);}catch(System.Threading.AbandonedMutexException){held=true;}
    if(!held)throw new Exception("unavailable");
    return RunLocked(pid,start,action,expected);
   }finally{if(held)gate.ReleaseMutex();}
  }
 }
 static string RunLocked(uint pid,long start,string action,string expected) {
  if(action!="inspect"&&action!="escape")throw new Exception("invalid_input");
  using(var target=Process.GetProcessById((int)pid)) {
   var pinned=target.Handle;if(Start(pid)!=start)throw new Exception("identity_mismatch");
   FreeConsole();if(!AttachConsole(pid))throw new Exception("unavailable");
   IntPtr input=new IntPtr(-1);
   try {
    input=CreateFile("CONIN$",action=="escape"?3221225472u:2147483648u,3,IntPtr.Zero,3,0,IntPtr.Zero);
    if(input==new IntPtr(-1))throw new Exception("unavailable");
    var first=Snapshot(pid,start,input);if(action=="inspect")return first;
    if(first!=expected||Snapshot(pid,start,input)!=expected||target.HasExited)throw new Exception("identity_mismatch");
    var key=new InputRecord{type=1,down=1,repeat=1,key=27,scan=1,character=(char)27};
    var release=key;release.down=0;uint written;
    if(!WriteConsoleInput(input,new[]{key,release},2,out written)||written!=2)throw new Exception("outcome_unknown");
    return first;
   } finally {if(input!=new IntPtr(-1))CloseHandle(input);FreeConsole();}
  }
 }
}
'@
try {
 $token=[VkConsoleInterrupt]::Run($vkProcessId,$vkStartedAt,$vkAction,$vkExpected)
 @{ok=$true;target=$token}|ConvertTo-Json -Compress
} catch {
 @{ok=$false;code=($_.Exception.GetBaseException().Message)}|ConvertTo-Json -Compress
 exit 1
}
