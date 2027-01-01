// Run the actual Task worker guide against a private, in-memory MCP fixture.
const assert = require("node:assert/strict")
const contextId = "topic", id = 7, url = "https://github.com/demo/project/pull/42"
const other = "https://github.com/demo/other/pull/42"
const task = {id, type:"task", status:"open", isDeleted:false}
const urlLinks = [{issueId:id, url:other}]
let calls = [], lost = false, ignoreWrite = false, unreadable = false
async function call(name, args) {
  calls.push(name)
  assert.equal(args.id ?? args.issueId, id)
  if (name === "get_task") return {task:{...task}}
  if (name === "list_url_links") return {urlLinks}
  if (ignoreWrite) return {task:{...task}}
  if (name === "update_task") {
    assert.deepEqual(args, {id, status:"next"})
    task.status = args.status
  } else if (name === "create_url_link") {
    assert.deepEqual(args, {issueId:id, url, title:"PR #42"})
    urlLinks.push(args)
  } else {
    assert.equal(name, "close_task")
    task.status = "done"
  }
  if (lost) throw Error("response lost")
  return unreadable ? {} : {task:{...task}}
}
async function run(phase, options = {}) {
  calls = []
  const snapshot = phase === "link" ? undefined : (await call("get_task", {id})).task
  return taskStep(call, {contextId, id, phase, task:snapshot, url, ...options})
}
async function test() {
  await assert.rejects(run("start", {id:8}))
  assert.deepEqual(calls, ["get_task"])
  ignoreWrite = true
  assert.equal((await run("start")).confirmed, false)
  ignoreWrite = false
  assert.deepEqual(await run("start"), {
    contextId, id, phase:"start", before:"open", after:"next", operation:"update_task", confirmed:true, failure:undefined
  })
  assert.deepEqual(calls, ["get_task", "update_task"])
  assert.deepEqual(await run("start"), {contextId, id, phase:"start", before:"next", after:"next", confirmed:true})
  assert.deepEqual(calls, ["get_task"])
  task.status = "open"
  unreadable = true
  assert.equal((await run("start")).confirmed, true)
  assert.deepEqual(calls, ["get_task", "update_task", "get_task"])
  unreadable = false
  const targets = [
    {url, headRefOid:"a".repeat(40), headRefName:"work", baseRefName:"main"},
    {url:other, headRefOid:"b".repeat(40), headRefName:"fix", baseRefName:"release"}
  ]
  const prs = targets.map(t => ({...t, state:"MERGED", mergedAt:"2026-01-01T00:00:00Z"}))
  const finish = {targets, prs, allComplete:true}
  await assert.rejects(run("finish", finish)) // missing link
  lost = true
  const result = await run("link")
  assert.equal(result.confirmed, true)
  assert.equal(result.link.url, url)
  assert.match(result.failure, /lost/)
  assert.deepEqual(calls, ["list_url_links", "create_url_link", "list_url_links"])
  assert.equal((await run("link")).confirmed, true)
  assert.deepEqual(calls, ["list_url_links", "list_url_links"])
  assert.equal(urlLinks.length, 2)
  // Both URLs are linked. Even with allComplete, one unmerged or mismatched PR blocks closing.
  const [first, second] = prs
  for (const change of [{state:"OPEN", mergedAt:null}, {state:"CLOSED"}, {mergedAt:null},
                        {mergedAt:"unknown"}, {url}, {headRefName:"else"}, {baseRefName:"main"},
                        {headRefOid:first.headRefOid}]) {
    await assert.rejects(run("finish", {...finish, prs:[first, {...second, ...change}]}))
    assert.ok(!calls.includes("close_task"))
  }
  for (const evidence of [{}, {pr:first, allComplete:true}, {targets, prs}, {...finish, allComplete:false},
                          {...finish, targets:[], prs:[]}, {...finish, prs:[first]},
                          {...finish, targets:[targets[0]], prs:[first]},
                          {...finish, targets:[targets[0], targets[0]]},
                          {...finish, targets:[targets[0], {...targets[1], headRefOid:""}]}]) {
    await assert.rejects(run("finish", evidence))
    assert.ok(!calls.includes("close_task"))
  }
  // Another PR blocks closing however its link is written, until the parent excludes it.
  const third = "https://github.com/demo/project/pull/43"
  for (const link of [third, third + "/files", third + "/changes", third + "/", third + "#issuecomment-1",
                      third + "?w=1", third + ".diff", third.replace("https", "http")]) {
    urlLinks.push({issueId:id, url:link})
    await assert.rejects(run("finish", finish), /外部リンク/, link)
    assert.ok(!calls.includes("close_task"))
    assert.equal((await run("finish", {...finish, excluded:[link]})).after, "done")
    task.status = "next"
    urlLinks.pop()
  }
  // The same PR is neither linked twice nor missing when its link has a suffix or another case.
  const plain = urlLinks.pop()
  for (const link of [url + "/files", url + "/changes", url + "/", url + "#issuecomment-1",
                      url.replace("demo", "Demo")]) {
    urlLinks.push({issueId:id, url:link})
    const found = await run("link")
    assert.equal(found.confirmed, true)
    assert.equal(found.link.url, link)
    assert.deepEqual(calls, ["list_url_links", "list_url_links"])
    assert.equal((await run("finish", finish)).after, "done")
    task.status = "next"
    urlLinks.pop()
  }
  urlLinks.push({issueId:id, url:url + "0"}) // pull/420 is not pull/42
  await assert.rejects(run("finish", finish))
  urlLinks.pop()
  urlLinks.push(plain)
  const closed = await run("finish", {...finish, prs:[second, first]})
  assert.equal(closed.after, "done")
  assert.equal(closed.prs.length, 2)
  assert.deepEqual(calls, ["get_task", "list_url_links", "close_task", "get_task"]) // response lost
  task.status = "next"
  lost = false
  assert.equal((await run("finish", finish)).confirmed, true)
  assert.deepEqual(calls, ["get_task", "list_url_links", "close_task"])
  assert.equal((await run("finish", finish)).confirmed, true)
  assert.ok(!calls.includes("close_task"))
  await assert.rejects(run("start"))
  assert.equal(task.status, "done")
}
test().catch(error => { console.error(error); process.exitCode = 1 })
