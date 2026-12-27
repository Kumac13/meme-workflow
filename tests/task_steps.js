// Run the actual child guide against a private, in-memory MCP fixture.
const assert = require("node:assert/strict")
const id = 7, url = "https://github.com/demo/project/pull/42"
const other = "https://github.com/demo/other/pull/42"
const task = {id, type:"task", status:"open", isDeleted:false}
const urlLinks = [{issueId:id, url:other}]
let calls = [], lost = false, ignoreWrite = false
async function call(name, args) {
  calls.push(name)
  assert.equal(args.id ?? args.issueId, id)
  if (name === "get_task") return {task:{...task}}
  if (name === "list_url_links") return {urlLinks}
  if (ignoreWrite) return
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
}
async function run(phase, options = {}) {
  calls = []
  const snapshot = (await call("get_task", {id})).task
  return taskStep(call, {id, phase, task:snapshot, url, ...options})
}
async function test() {
  await assert.rejects(run("start", {id:8}))
  assert.deepEqual(calls, ["get_task"])
  ignoreWrite = true
  assert.equal((await run("start")).confirmed, false)
  ignoreWrite = false
  assert.deepEqual(await run("start"), {
    id, before:"open", after:"next", operation:"update_task", confirmed:true, failure:undefined
  })
  assert.deepEqual(calls, ["get_task", "update_task", "get_task"])
  assert.equal((await run("start")).confirmed, true)
  assert.deepEqual(calls, ["get_task", "get_task"])
  const pr = {url, state:"MERGED", mergedAt:"2026-01-01T00:00:00Z"}
  const finish = {pr, allComplete:true}
  await assert.rejects(run("finish", finish)) // missing link
  lost = true
  const result = await run("link")
  assert.equal(result.confirmed, true)
  assert.equal(result.link.url, url)
  assert.match(result.failure, /lost/)
  assert.deepEqual(calls, ["get_task", "list_url_links", "create_url_link", "list_url_links"])
  assert.equal((await run("link")).confirmed, true)
  assert.deepEqual(calls, ["get_task", "list_url_links", "list_url_links"])
  assert.equal(urlLinks.length, 2)
  for (const evidence of [{}, {pr}, {allComplete:false, pr}, {pr:{...pr, state:"CLOSED"}, allComplete:true},
                          {pr:{...pr, url:other}, allComplete:true}, {pr:{...pr, mergedAt:null}, allComplete:true}]) {
    await assert.rejects(run("finish", evidence))
    assert.ok(!calls.includes("close_task"))
  }
  await assert.rejects(run("finish", {...finish, task:{...task, commentsCount:1}}))
  assert.ok(!calls.includes("close_task"))
  assert.equal((await run("finish", finish)).after, "done")
  assert.deepEqual(calls, ["get_task", "list_url_links", "get_task", "close_task", "get_task"])
  assert.equal((await run("finish", finish)).confirmed, true)
  assert.ok(!calls.includes("close_task"))
  await assert.rejects(run("start"))
  assert.equal(task.status, "done")
}
test().catch(error => { console.error(error); process.exitCode = 1 })
