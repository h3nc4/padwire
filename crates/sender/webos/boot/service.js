// Starts the sender service from a persistent activity, which the activity manager restores at every boot.
var Service = require('webos-service');
var fs = require('fs');
var path = require('path');

var name = 'com.h3nc4.padwire.boot';
var service = new Service(name);
// The jail of a JS service mounts no other part of /media/developer, and the boot after an install opens this folder to it.
var log = path.join(__dirname, 'boot-' + process.getuid() + '.log');
// The log and its one older copy stay under this size each, since the screen keeps them on flash.
var logCap = 64 * 1024;

// The sender cannot connect its socket without a route, so a link coming up is its start condition.
var activity = {
  name: name + '.start',
  description: 'start the padwire sender once the network is connected',
  type: { foreground: true, persist: true, continuous: true, explicit: true },
  trigger: {
    method: 'luna://com.webos.service.connectionmanager/getStatus',
    params: { subscribe: true },
    where: {
      or: [
        { prop: ['wired', 'state'], op: '=', val: 'connected' },
        { prop: ['wifi', 'state'], op: '=', val: 'connected' }
      ]
    }
  },
  callback: { method: 'luna://' + name + '/start', params: {} }
};

function note(line) {
  var uptime = '?';
  try {
    uptime = fs.readFileSync('/proc/uptime', 'utf8').split(' ')[0];
  } catch (e) {}
  try {
    if (fs.statSync(log).size >= logCap) {
      fs.renameSync(log, log + '.1');
    }
  } catch (e) {}
  try {
    fs.appendFileSync(log, 'uptime=' + uptime + ' ' + line + '\n');
  } catch (e) {}
}

function activityCall(method, params, done) {
  service.call('luna://com.webos.service.activitymanager/' + method, params, function (reply) {
    note(method + ' ' + JSON.stringify(reply.payload));
    done(reply.payload);
  });
}

// A first create without replace reports whether the activity was still there, such as after a boot.
var alreadyExists = 17;
service.register('register', function (message) {
  activityCall('create', { activity: activity, start: true }, function (first) {
    if (first.returnValue) {
      message.respond({ returnValue: true, existed: false, activityId: first.activityId });
      return;
    }
    if (first.errorCode !== alreadyExists) {
      message.respond(first);
      return;
    }
    activityCall('create', { activity: activity, start: true, replace: true }, function (second) {
      second.existed = true;
      second.firstError = first.errorText;
      message.respond(second);
    });
  });
});

service.register('unregister', function (message) {
  activityCall('cancel', { activityName: activity.name }, function (reply) {
    message.respond(reply);
  });
});

// The sender never registers on the bus, and this call doesn't get a reply while the sender runs.
// The process exits, because a later call from it would queue behind this one and start nothing.
service.register('start', function (message) {
  service.call('luna://com.h3nc4.padwire.service/start', {}, function (reply) {
    note('sender ' + JSON.stringify(reply.payload));
  });
  note('start from ' + message.sender);
  message.respond({ returnValue: true });
  // The activity has been found gone after a boot. A create logs whether it's still there and restores it if not.
  setTimeout(function () {
    activityCall('create', { activity: activity, start: true }, function () {});
  }, 2000);
  setTimeout(function () {
    process.exit(0);
  }, 3000);
});
