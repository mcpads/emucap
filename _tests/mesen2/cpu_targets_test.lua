package.path = (os.getenv('EMUCAP_ADAPTER_DIR') or '.') .. '/?.lua;' .. package.path
local Targets = require('emucap_cpu_targets')
local function setup(native)
  return Targets.new({cpu_type='snes',default_memtype='snesMemory',
    cpu_target={id='main',aliases={'65816'},disassembly_modes={'auto','65816'}},
    auxiliary_cpu_targets={{id='spc700',aliases={'spc'},cpu_type='spc',required_api='disassembleSpc',
      memory_type='spcMemory',physical_regions={'spcRam'},disassembly_modes={'auto','spc700'}}}},
    {cpuType={snes=0,spc=1},disassembleSpc=native and function() end or nil})
end
local t=setup(true)
assert(t:resolve().id=='main' and t:resolve('SPC').id=='spc700')
assert(t:memory('spcRam').native==1 and t:memory('snesMemory').native==0)
assert(not t:resolve('bogus'))
local p={cpu='spc',unit='instructions'}
assert(not t:validate('step',p) and p.cpu=='spc700' and p._cpu_type==1)
assert(t:validate('step',{cpu='spc',unit='frames'}))
assert(t:validate('disassemble',{cpu='spc',mode='65816'}))
assert(t:validate('disassemble',{cpu='spc',memory_type='snesMemory'}))
assert(not t:validate('disassemble',{cpu='spc',memory_type='spcRam',mode='SPC700'}))
local old=setup(false)
assert(not old:resolve('spc'))
p={}; assert(not old:validate('step',p) and p._cpu_type==nil)
assert(#old:catalog(function(x) return x end)==1)
print('Mesen CPU selection and old-host admission passed')
