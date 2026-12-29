// Run against browser_fixture with PROMPTLIST_TEST_LOGIN=1. No mail, Google,
// Spotify or external network requests. Only read the fixture's temp mailbox.
const {chromium}=require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const mailbox=path.join(process.argv[2],'test-mailbox.txt');
const url='http://127.0.0.1:8788/';
(async()=>{
  const browser=await chromium.launch({headless:true,channel:'chrome'});
  try {
    const page=await browser.newPage();
    page.setDefaultTimeout(6000);
    const errors=[];
    page.on('pageerror',e=>errors.push(e.message));
    await page.route('**/*',route=>{
      // Simulate a returning browser holding the previous one-hour cache.
      if (route.request().url() === url+'app.js' || route.request().url() === url+'style.css')
        return route.fulfill({status:200,body:''});
      if(route.request().url().startsWith(url))return route.continue();
      if(route.request().url()==='https://accounts.google.com/gsi/client'){
        return route.fulfill({contentType:'text/javascript',body:`
          window.google={accounts:{id:{
            initialize(options){this.options=options},
            renderButton(node){
              if(!this.options.nonce || !this.options.client_id)throw Error('Missing parameters');
              const button=document.createElement('button');
              button.type='button';button.textContent='Continue with Google';
              button.onclick=()=>this.options.callback({credential:'invalid-fixture'});
              node.append(button);
            }
          }}};
        `});
      }
      errors.push(route.request().url().split('?')[0]);
      return route.abort();
    });
    const click=name=>page.getByRole('button',{name,exact:true}).click();
    const fits=async()=>{
      assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth &&
        [...document.querySelectorAll('.signin-panel input:not([type=hidden]),.signin-panel button')].every(el=>{
          const b=el.getBoundingClientRect();return b.x>=0&&b.right<=innerWidth;
        })));
    };
    for (const width of [1440,390,320]){
      await page.setViewportSize({width,height:width===320?568:800});
      const response=await page.goto(url);
      assert.match(response.headers()['content-security-policy'],/img-src 'self' data:;/);
      assert.match(await page.locator('link[rel=stylesheet]').getAttribute('href'),/^\/style\.css\?v=[0-9a-f]{16}$/);
      await page.getByText('Continue with Google').waitFor();
      await fits();
      assert(await page.evaluate(()=>document.querySelector('.signin-panel').getBoundingClientRect().top >= document.querySelector('main').getBoundingClientRect().top));
      await page.screenshot({path:'/tmp/promptlist-login-'+width+'.png'});
    }
    await click('Continue with Google');
    await page.getByText(/Google sign-in failed/).waitFor();
    const send=async address=>{
      await page.locator('#address').fill(address);
      await click('Email me a code');
      await page.locator('#code').waitFor();
      const code=fs.readFileSync(mailbox,'utf8').trim();
      assert(/^\d{6}$/.test(code));
      assert(!(await page.content()).includes(code));
      await fits();
      return code;
    };
    const first=await send('new@example.test');
    await page.screenshot({path:'/tmp/promptlist-verify.png'});
    await click('Resend code');
    await page.getByText(/Wait a minute/).waitFor();
    await page.locator('#code').fill(first==='000000'?'111111':'000000');
    await click('Sign in');
    await page.getByText(/Incorrect code/).waitFor();
    await page.locator('#code').fill(first);
    await click('Sign in');
    await page.getByText('Link Spotify').waitFor();
    assert.equal(await page.locator('#radio-player,nav').count(),0);
    await click('Use another account');
    const second=await send('returning@example.test');
    await page.locator('#code').fill(second);
    await click('Sign in');
    await page.getByRole('button',{name:'Account menu'}).waitFor();
    assert.equal(await page.locator('#auto-sync').count(),0);
    await page.goto(url+'?tab=settings');
    await page.getByText('Remove linked sign-ins',{exact:true}).click();
    await page.locator('[action="/auth/unlink"] input[type=checkbox]').check();
    await click('Remove sign-ins');
    await page.locator('[title="Linked sign-ins removed."]').waitFor({state:'attached'});
    await click('Account menu');
    await click('Sign out');
    await page.getByText('Email me a code').waitFor();
    assert.deepEqual(errors,[]);
    console.log('Promptlist sign-in browser checks passed');
  } finally {await browser.close();}
})().catch(err=>{console.error(err);process.exitCode=1});
