<?php
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Uses the Docker page of Unraid's web interface without a browser:
//
//   php dockerman.php create my-assimilate.xml < values.json
//   php dockerman.php update assimilate
//
// "create" is Docker > Add Container with a template: the form as the page's
// JavaScript fills it, with the values of the JSON object typed into the
// fields of these names, sent to the script the form is sent to. "update" is
// what the page does after it has pulled a newer image.

const DOCROOT = '/usr/local/emhttp';
const PAGE = DOCROOT . '/plugins/dynamix.docker.manager/include/CreateDocker.php';

function refuse(string $why): never
{
    fwrite(STDERR, "$why\n");
    exit(1);
}

/** The value a field shows before anything is typed into it. */
function shown(array $config): string
{
    $options = explode('|', $config['Default']);
    // The page makes a list of these, and a list shows its first entry.
    if ($config['Type'] === 'Variable' && count($options) > 1) {
        return in_array($config['Value'], $options, true) ? $config['Value'] : $options[0];
    }
    return $config['Value'];
}

/** What the browser sends for the form of a template. */
function form(string $template, array $values): array
{
    $settings = xmlToVar($template);
    preg_match_all('/name="cont([A-Za-z]+)"/', file_get_contents(PAGE), $fields);
    $post = ['TSstatedir' => '', 'sourceTemplate' => basename($template)];
    foreach (array_unique($fields[1]) as $field) {
        $post["cont$field"] = $settings[$field] ?? '';
    }
    // Checkboxes: they are sent only when they are on.
    unset($post['contTailscale'], $post['contPrivileged']);
    if ($settings['Privileged'] === 'true') {
        $post['contPrivileged'] = 'on';
    }
    foreach ($settings['Config'] as $config) {
        $value = $values[$config['Name']] ?? shown($config);
        unset($values[$config['Name']]);
        if ($config['Required'] === 'true' && $value === '') {
            refuse("the form asks for a value: {$config['Name']}");
        }
        $post['confValue'][] = $value;
        foreach (['Name', 'Target', 'Default', 'Mode', 'Description', 'Type', 'Display', 'Required', 'Mask'] as $key) {
            $post["conf$key"][] = $config[$key];
        }
    }
    if ($values !== []) {
        refuse('the form has no field: ' . implode(', ', array_keys($values)));
    }
    return $post;
}

[, $action, $name] = $argv;
$_SERVER['DOCUMENT_ROOT'] = DOCROOT;
chdir(DOCROOT);
$docroot = DOCROOT;
$var = parse_ini_file('state/var.ini');
require_once DOCROOT . '/plugins/dynamix.docker.manager/include/DockerClient.php';

if ($action === 'create') {
    // The page works these out before it reads a template.
    $subnet = DockerUtil::network(DockerUtil::custom());
    $values = json_decode(stream_get_contents(STDIN), true, flags: JSON_THROW_ON_ERROR);
    $_POST = form($dockerManPaths['templates-user'] . "/$name", $values);
} elseif ($action === 'update') {
    // Without "mute" the page pulls the image first.
    $_GET = ['updateContainer' => 'true', 'ct' => [$name], 'mute' => 'true'];
} else {
    refuse("neither create nor update: $action");
}
require PAGE;
