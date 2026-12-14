;(async () => {
  const get = id => document.getElementById(id)
  for (let i = 0; i < 80 && !get('pick')?.textContent.includes('Choose file'); i++) {
    await new Promise(resolve => setTimeout(resolve, 50))
  }
  if (!get('pick')?.textContent.includes('Choose file')) throw Error('startup')
  const check = ok => { if (!ok) throw Error('interaction') }
  const { variant, value, steps } = window.factoryWorkflow
  for (const action of steps) {
    if (action === 'devices' || action === 'receive') {
      get(action === 'devices' ? 'lan' : 'receive').click()
      check(get('modal').open && get('title').textContent === (action === 'devices' ? 'Encrypted devices' : 'Receive via link'))
      get('close').click()
      check(!get('modal').open && get('scope').textContent === 'Devices off')
    } else {
      get('landscape').click()
      check(!get('environment').hidden && get('landscape').getAttribute('aria-expanded') === 'true')
      const options = get(action).querySelectorAll('button[data-key]')
      const choice = options[value % options.length]
      choice.click()
      check(choice.getAttribute('aria-pressed') === 'true')
      check([...options].filter(option => option.getAttribute('aria-pressed') === 'true').length === 1)
      if (variant === 'escape') document.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape'}))
      else get('doneScene').click()
      check(get('environment').hidden && get('landscape').getAttribute('aria-expanded') === 'false')
    }
    check(!get('pick').disabled)
  }
  document.title = 'RELAY_UI_PASS'
})().catch(error => { document.title = 'RELAY_UI_FAIL ' + error.message })
